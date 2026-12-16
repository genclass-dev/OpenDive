// Provider configuration: which service, which model, which key, and the request quirks.
//
// Role: the serde type a settings file or the environment turns into, plus the presets.
// Invariants:
// - Every field has a default, so `{"service":"groq"}` is a complete configuration: empty
//   fields are filled from the service table (`defaults.rs`) when the provider is built.
// - The API key never appears in `Debug` output.
// - Reading the environment goes through `from_lookup`, so tests never touch process state.

use std::collections::BTreeMap;
use std::fmt;

use opendive_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::defaults::{self, ServiceInfo};

/// The wire format a provider speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderKind {
    /// OpenAI-style `POST {base_url}/chat/completions` with server-sent events.
    #[serde(rename = "openai-compat", alias = "openai", alias = "openai_compat")]
    OpenAiCompat,
    /// Anthropic `POST {base_url}/messages` with server-sent events.
    #[serde(rename = "anthropic")]
    Anthropic,
    /// The scripted provider; no network.
    #[serde(rename = "mock")]
    Mock,
}

/// A service with a preset. `Custom` is any other OpenAI-compatible server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    OpenAi,
    Anthropic,
    OpenRouter,
    Groq,
    Cerebras,
    Gemini,
    Xai,
    Mistral,
    DeepSeek,
    Together,
    Fireworks,
    Azure,
    #[default]
    Ollama,
    LmStudio,
    LlamaCpp,
    Vllm,
    Custom,
    Mock,
}

impl Service {
    /// The name used in configuration and in provider ids ("openai", "groq", ...).
    pub fn name(self) -> &'static str {
        defaults::info(self).name
    }

    /// The service with this name; a few common spellings are accepted ("claude", "grok").
    pub fn from_name(name: &str) -> Option<Service> {
        defaults::info_by_name(name).map(|i| i.service)
    }

    /// The table row: default base URL, model, key variables.
    pub fn info(self) -> &'static ServiceInfo {
        defaults::info(self)
    }

    /// Every service that has a preset.
    pub fn all() -> impl Iterator<Item = Service> {
        defaults::SERVICES.iter().map(|i| i.service)
    }
}

/// What to favour when a model offers a choice between answering sooner and thinking longer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speed {
    /// Ask for the lowest reasoning effort the model accepts. The default: OpenDive acts in
    /// real time.
    #[default]
    #[serde(alias = "fastest", alias = "speed", alias = "low")]
    Fast,
    /// Send no effort setting; the service's own default applies.
    #[serde(alias = "default", alias = "auto", alias = "medium")]
    Balanced,
    /// Ask for high effort.
    #[serde(alias = "quality", alias = "high", alias = "slow")]
    Thorough,
}

/// Which request field carries the output limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaxTokensField {
    MaxTokens,
    MaxCompletionTokens,
}

impl MaxTokensField {
    pub(crate) fn key(self) -> &'static str {
        match self {
            MaxTokensField::MaxTokens => "max_tokens",
            MaxTokensField::MaxCompletionTokens => "max_completion_tokens",
        }
    }
    pub(crate) fn other(self) -> Self {
        match self {
            MaxTokensField::MaxTokens => MaxTokensField::MaxCompletionTokens,
            MaxTokensField::MaxCompletionTokens => MaxTokensField::MaxTokens,
        }
    }
}

/// How the API key is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthStyle {
    /// `Authorization: Bearer KEY`.
    Bearer,
    /// `x-api-key: KEY` (Anthropic).
    XApiKey,
    /// `api-key: KEY` (Azure OpenAI).
    #[serde(rename = "api-key")]
    ApiKeyHeader,
    /// No key header, even when a key is configured.
    None,
}

/// The request differences between services, after presets and overrides were applied.
#[derive(Clone, Debug, PartialEq)]
pub struct Quirks {
    /// The field that carries `ModelRequest::max_tokens`.
    pub max_tokens_field: MaxTokensField,
    /// Whether `temperature` is sent.
    pub temperature: bool,
    /// Whether `stream_options.include_usage` is sent (OpenAI-compatible servers).
    pub stream_usage: bool,
    /// Fields added to the request body when the speed preference is `Fast`. Each top-level
    /// key is optional: a server that rejects one gets the request again without it.
    pub fast_body: Map<String, Value>,
    /// How the key is sent.
    pub auth: AuthStyle,
    /// Ask the server which model it serves when none is configured.
    pub discover_model: bool,
    /// Drop a leading `<think>...</think>` block from the reply text.
    pub strip_think: bool,
}

/// Per-configuration overrides of `Quirks`. `None` keeps the service's value.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuirkOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_field: Option<MaxTokensField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_usage: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast_body: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthStyle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discover_model: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strip_think: Option<bool>,
}

impl QuirkOverrides {
    fn is_empty(&self) -> bool {
        *self == QuirkOverrides::default()
    }
}

/// Which provider to build and how to reach it.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConfig {
    /// The wire format. `None` takes the service's (`anthropic` for Anthropic, `mock` for the
    /// mock, `openai-compat` for everything else).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ProviderKind>,
    /// The service whose preset fills the empty fields. Default: a local Ollama.
    pub service: Service,
    /// API root without the endpoint path, for example `https://api.openai.com/v1`. Empty
    /// takes the service's. A query string (Azure `?api-version=...`) is kept.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    /// The API key or token. Empty for local servers.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    /// Model id. Empty takes the service's default, or asks the server.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Whether images are sent. `None` asks the service table: yes when the model in use is
    /// the service's default and reads images, or when every model of the service does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
    /// Speed preference.
    pub speed: Speed,
    /// Extra HTTP headers, sent on every request. They replace built-in headers of the same
    /// name (for example `anthropic-version`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Extra fields merged into the JSON request body. They replace built-in fields of the
    /// same name and are never dropped on a retry.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub extra_body: Map<String, Value>,
    /// Overrides of the service's request quirks.
    #[serde(skip_serializing_if = "QuirkOverrides::is_empty")]
    pub quirks: QuirkOverrides,
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = if self.api_key.is_empty() { "" } else { "<set>" };
        f.debug_struct("ProviderConfig")
            .field("kind", &self.kind)
            .field("service", &self.service)
            .field("base_url", &self.base_url)
            .field("api_key", &key)
            .field("model", &self.model)
            .field("vision", &self.vision)
            .field("speed", &self.speed)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("extra_body", &self.extra_body)
            .field("quirks", &self.quirks)
            .finish()
    }
}

/// A configuration with every blank filled in; what the providers are built from.
#[derive(Clone, Debug)]
pub(crate) struct Resolved {
    pub kind: ProviderKind,
    pub service: Service,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub vision: bool,
    pub speed: Speed,
    pub headers: BTreeMap<String, String>,
    pub extra_body: Map<String, Value>,
    pub quirks: Quirks,
}

impl ProviderConfig {
    /// The preset of a service, with its default base URL and model written out so they can
    /// be shown and edited.
    pub fn preset(service: Service) -> Self {
        let info = service.info();
        Self {
            kind: Some(info.kind),
            service,
            base_url: info.base_url.to_string(),
            model: info.model.to_string(),
            ..Self::default()
        }
    }

    /// The preset with this name ("openai", "anthropic", "openrouter", "groq", "cerebras",
    /// "gemini", "xai", "mistral", "deepseek", "together", "fireworks", "azure", "ollama",
    /// "lmstudio", "llamacpp", "vllm", "custom", "mock").
    pub fn named(name: &str) -> Option<Self> {
        Service::from_name(name).map(Self::preset)
    }

    /// Any OpenAI-compatible server at `base_url`.
    pub fn custom(base_url: impl Into<String>) -> Self {
        let mut cfg = Self::preset(Service::Custom);
        cfg.base_url = base_url.into();
        cfg
    }

    /// Set the model.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Set the API key.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = key.into();
        self
    }

    /// Set the base URL.
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Turn image input on or off.
    pub fn with_vision(mut self, on: bool) -> Self {
        self.vision = Some(on);
        self
    }

    /// Set the speed preference.
    pub fn with_speed(mut self, speed: Speed) -> Self {
        self.speed = speed;
        self
    }

    /// Add an HTTP header.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Add a field to the request body.
    pub fn with_body_field(mut self, name: impl Into<String>, value: Value) -> Self {
        self.extra_body.insert(name.into(), value);
        self
    }

    /// The wire format this configuration resolves to.
    pub fn wire(&self) -> ProviderKind {
        self.kind.unwrap_or(self.service.info().kind)
    }

    /// The model id that will be requested: the configured one, else the service's default.
    /// Empty means the server is asked when the first request is made.
    pub fn effective_model(&self) -> &str {
        if self.model.trim().is_empty() {
            self.service.info().model
        } else {
            self.model.trim()
        }
    }

    /// Whether images will be sent (see `vision`).
    pub fn effective_vision(&self) -> bool {
        let info = self.service.info();
        self.vision.unwrap_or_else(|| {
            let model = self.model.trim();
            let is_default = model.is_empty() || model == info.model;
            info.vision_all || (is_default && info.vision)
        })
    }

    /// The base URL that will be used: the configured one, else the service's default.
    pub fn effective_base_url(&self) -> &str {
        if self.base_url.trim().is_empty() {
            self.service.info().base_url
        } else {
            self.base_url.trim()
        }
    }

    /// Read the configuration from the process environment. See `from_lookup`.
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Like `from_env`, but when the environment names no service `fallback` is asked for one
    /// before the local Ollama is taken. See `from_lookup_or`.
    pub fn from_env_or<D>(fallback: D) -> Self
    where
        D: FnOnce() -> Option<Service>,
    {
        Self::from_lookup_or(|name| std::env::var(name).ok(), fallback)
    }

    /// Read the configuration from a lookup function (the environment, or a map in tests).
    ///
    /// - `OPENDIVE_PROVIDER`: a preset name. Without it the service is taken from
    ///   `OPENDIVE_BASE_URL` when its host is a known service, else from the first key that
    ///   is set, in the order OPENAI_API_KEY, ANTHROPIC_API_KEY (or ANTHROPIC_AUTH_TOKEN),
    ///   OPENROUTER_API_KEY, GROQ_API_KEY, CEREBRAS_API_KEY, GEMINI_API_KEY (or
    ///   GOOGLE_API_KEY), XAI_API_KEY, MISTRAL_API_KEY, DEEPSEEK_API_KEY, TOGETHER_API_KEY,
    ///   FIREWORKS_API_KEY, AZURE_OPENAI_API_KEY. With none of them: a local Ollama.
    /// - `OPENDIVE_MODEL`, `OPENDIVE_BASE_URL`, `OPENDIVE_API_KEY` override the preset.
    /// - `OPENDIVE_VISION` (1/0/true/false) and `OPENDIVE_SPEED` (fast/balanced/thorough).
    /// - Azure also reads `AZURE_OPENAI_ENDPOINT` and `AZURE_OPENAI_DEPLOYMENT`.
    /// - `OLLAMA_HOST` moves the local Ollama.
    pub fn from_lookup<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::from_lookup_or(get, || None)
    }

    /// `from_lookup` with one more place to look. When no variable names a service (no
    /// `OPENDIVE_PROVIDER`, no `OPENDIVE_BASE_URL`, no `OPENDIVE_API_KEY` and no service's own
    /// key variable), `fallback` is asked; only when it has none either is it a local Ollama.
    /// The other variables (`OPENDIVE_MODEL` and so on) apply to the service it returns too.
    pub fn from_lookup_or<F, D>(get: F, fallback: D) -> Self
    where
        F: Fn(&str) -> Option<String>,
        D: FnOnce() -> Option<Service>,
    {
        let var = |name: &str| {
            get(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let explicit_key = var("OPENDIVE_API_KEY");
        let base_url = var("OPENDIVE_BASE_URL");

        let named = var("OPENDIVE_PROVIDER").and_then(|n| Service::from_name(&n));
        let from_url = base_url.as_deref().map(service_for_url);
        let service = named.or(from_url).unwrap_or_else(|| {
            if explicit_key.is_some() {
                // A key with no provider and no URL: the most common meaning is OpenAI.
                return Service::OpenAi;
            }
            defaults::SERVICES
                .iter()
                .filter(|i| !i.local && !i.key_env.is_empty())
                .find(|i| i.key_env.iter().any(|k| var(k).is_some()))
                .map(|i| i.service)
                .or_else(fallback)
                .unwrap_or(Service::Ollama)
        });

        let mut cfg = Self::preset(service);
        let info = service.info();

        // The key: the explicit one, else the service's own variables.
        let mut key_var_used = None;
        cfg.api_key = explicit_key.unwrap_or_else(|| {
            for k in info.key_env {
                if let Some(v) = var(k) {
                    key_var_used = Some(*k);
                    return v;
                }
            }
            String::new()
        });
        if service == Service::Anthropic && key_var_used == Some("ANTHROPIC_AUTH_TOKEN") {
            // An OAuth token, not an API key: it goes in the Authorization header.
            cfg.quirks.auth = Some(AuthStyle::Bearer);
        }

        if let Some(url) = base_url {
            cfg.base_url = url;
        } else {
            match service {
                Service::Azure => {
                    if let Some(endpoint) = var("AZURE_OPENAI_ENDPOINT") {
                        cfg.base_url = azure_base_url(&endpoint);
                    }
                }
                Service::Ollama => {
                    if let Some(host) = var("OLLAMA_HOST") {
                        cfg.base_url = ollama_base_url(&host);
                    }
                }
                Service::OpenAi => {
                    if let Some(url) = var("OPENAI_BASE_URL") {
                        cfg.base_url = url;
                    }
                }
                Service::Anthropic => {
                    if let Some(url) = var("ANTHROPIC_BASE_URL") {
                        cfg.base_url = anthropic_base_url(&url);
                    }
                }
                _ => {}
            }
        }

        if let Some(model) = var("OPENDIVE_MODEL") {
            cfg.model = model;
        } else if service == Service::Azure {
            if let Some(deployment) = var("AZURE_OPENAI_DEPLOYMENT") {
                cfg.model = deployment;
            }
        }
        if let Some(v) = var("OPENDIVE_VISION").and_then(|v| parse_bool(&v)) {
            cfg.vision = Some(v);
        }
        if let Some(s) = var("OPENDIVE_SPEED").and_then(|v| parse_speed(&v)) {
            cfg.speed = s;
        }
        cfg
    }

    /// Fill every blank from the service table and check what cannot be defaulted.
    pub(crate) fn resolve(&self) -> Result<Resolved> {
        let kind = self.wire();
        let base_url = self.effective_base_url().trim_end_matches('/').to_string();
        let model = self.effective_model().to_string();

        // Quirks come from the wire format's service when a custom URL speaks Anthropic.
        let quirk_service = match (kind, self.service) {
            (ProviderKind::Anthropic, s) if s != Service::Anthropic => Service::Anthropic,
            (_, s) => s,
        };
        let mut quirks = defaults::quirks(quirk_service, &model);
        let o = &self.quirks;
        if let Some(v) = o.max_tokens_field {
            quirks.max_tokens_field = v;
        }
        if let Some(v) = o.temperature {
            quirks.temperature = v;
        }
        if let Some(v) = o.stream_usage {
            quirks.stream_usage = v;
        }
        if let Some(v) = &o.fast_body {
            quirks.fast_body = v.clone();
        }
        if let Some(v) = o.auth {
            quirks.auth = v;
        }
        if let Some(v) = o.discover_model {
            quirks.discover_model = v;
        }
        if let Some(v) = o.strip_think {
            quirks.strip_think = v;
        }

        if kind != ProviderKind::Mock {
            if base_url.is_empty() {
                return Err(Error::Model(match self.service {
                    Service::Azure => "azure: no base URL. Set OPENDIVE_BASE_URL (or AZURE_OPENAI_ENDPOINT) to https://YOUR-RESOURCE-NAME.openai.azure.com/openai/v1".to_string(),
                    s => format!("{}: no base URL. Set OPENDIVE_BASE_URL to the server's API root, for example http://127.0.0.1:8000/v1", s.name()),
                }));
            }
            if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
                return Err(Error::Model(format!(
                    "{}: the base URL must start with http:// or https:// (got \"{}\")",
                    self.service.name(),
                    base_url
                )));
            }
            if model.is_empty() && !quirks.discover_model {
                return Err(Error::Model(match self.service {
                    Service::Azure => "azure: no model. Set OPENDIVE_MODEL (or AZURE_OPENAI_DEPLOYMENT) to your deployment name".to_string(),
                    s => format!("{}: no default model is known for this service. Set OPENDIVE_MODEL (or `model` in the configuration)", s.name()),
                }));
            }
        }

        Ok(Resolved {
            kind,
            service: self.service,
            base_url,
            api_key: self.api_key.trim().to_string(),
            model,
            vision: self.effective_vision(),
            speed: self.speed,
            headers: self.headers.clone(),
            extra_body: self.extra_body.clone(),
            quirks,
        })
    }
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_speed(v: &str) -> Option<Speed> {
    match v.to_ascii_lowercase().as_str() {
        "fast" | "fastest" | "speed" | "low" => Some(Speed::Fast),
        "balanced" | "default" | "auto" | "medium" => Some(Speed::Balanced),
        "thorough" | "quality" | "high" | "slow" => Some(Speed::Thorough),
        _ => None,
    }
}

/// The host part of a URL, lower-cased, without port, user info or brackets.
pub(crate) fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let host = if let Some(stripped) = host_port.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.to_ascii_lowercase()
}

/// Whether a URL points at this computer.
pub(crate) fn is_loopback(url: &str) -> bool {
    let host = url_host(url);
    host == "localhost"
        || host == "::1"
        || host == "0.0.0.0"
        || host.starts_with("127.")
        || host.ends_with(".localhost")
}

/// The service a base URL belongs to, by host (and by the usual local ports).
pub(crate) fn service_for_url(url: &str) -> Service {
    let host = url_host(url);
    let ends = |suffix: &str| host == suffix || host.ends_with(&format!(".{suffix}"));
    if ends("openai.com") {
        Service::OpenAi
    } else if ends("anthropic.com") {
        Service::Anthropic
    } else if ends("openrouter.ai") {
        Service::OpenRouter
    } else if ends("groq.com") {
        Service::Groq
    } else if ends("cerebras.ai") {
        Service::Cerebras
    } else if ends("googleapis.com") {
        Service::Gemini
    } else if ends("x.ai") {
        Service::Xai
    } else if ends("mistral.ai") {
        Service::Mistral
    } else if ends("deepseek.com") {
        Service::DeepSeek
    } else if ends("together.xyz") || ends("together.ai") {
        Service::Together
    } else if ends("fireworks.ai") {
        Service::Fireworks
    } else if ends("azure.com") {
        Service::Azure
    } else if is_loopback(url) {
        let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        match authority.rsplit_once(':').map(|(_, p)| p) {
            Some("11434") => Service::Ollama,
            Some("1234") => Service::LmStudio,
            Some("8080") => Service::LlamaCpp,
            Some("8000") => Service::Vllm,
            _ => Service::Custom,
        }
    } else {
        Service::Custom
    }
}

/// `https://name.openai.azure.com` -> `https://name.openai.azure.com/openai/v1`.
fn azure_base_url(endpoint: &str) -> String {
    let e = endpoint.trim().trim_end_matches('/');
    if e.contains("/openai/") || e.ends_with("/openai") {
        if e.ends_with("/openai") {
            format!("{e}/v1")
        } else {
            e.to_string()
        }
    } else {
        format!("{e}/openai/v1")
    }
}

/// `OLLAMA_HOST` is `host`, `host:port` or a URL; the API root is `/v1` under it.
fn ollama_base_url(host: &str) -> String {
    let h = host.trim().trim_end_matches('/');
    let with_scheme = if h.contains("://") {
        h.to_string()
    } else {
        format!("http://{h}")
    };
    let authority_has_port = {
        let rest = with_scheme.split_once("://").map(|(_, r)| r).unwrap_or("");
        let authority = rest.split('/').next().unwrap_or("");
        authority
            .rsplit_once(':')
            .is_some_and(|(_, p)| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty())
    };
    let with_port = if authority_has_port || with_scheme.starts_with("https://") {
        with_scheme
    } else {
        format!("{with_scheme}:11434")
    };
    let with_port = with_port.replace("://0.0.0.0", "://127.0.0.1");
    if with_port.ends_with("/v1") {
        with_port
    } else {
        format!("{with_port}/v1")
    }
}

/// `ANTHROPIC_BASE_URL` is the host root by the SDKs' convention; the API root is `/v1`.
fn anthropic_base_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.ends_with("/v1") {
        u.to_string()
    } else {
        format!("{u}/v1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name: &str| map.get(name).cloned()
    }

    #[test]
    fn nothing_set_means_local_ollama() {
        let cfg = ProviderConfig::from_lookup(env(&[]));
        assert_eq!(cfg.service, Service::Ollama);
        assert_eq!(cfg.base_url, "http://127.0.0.1:11434/v1");
        assert!(cfg.api_key.is_empty());
        let r = cfg.resolve().unwrap();
        assert!(r.quirks.discover_model);
        assert_eq!(r.kind, ProviderKind::OpenAiCompat);
    }

    #[test]
    fn the_fallback_is_asked_only_when_the_environment_names_no_service() {
        let cfg = ProviderConfig::from_lookup_or(env(&[]), || Some(Service::Groq));
        assert_eq!(cfg.service, Service::Groq);
        assert_eq!(cfg.base_url, "https://api.groq.com/openai/v1");
        assert!(cfg.api_key.is_empty());

        // The other variables still apply to the service the fallback gave.
        let cfg = ProviderConfig::from_lookup_or(env(&[("OPENDIVE_MODEL", "m")]), || {
            Some(Service::OpenAi)
        });
        assert_eq!(cfg.service, Service::OpenAi);
        assert_eq!(cfg.model, "m");

        // No fallback either: a local Ollama, as before.
        let cfg = ProviderConfig::from_lookup_or(env(&[]), || None);
        assert_eq!(cfg.service, Service::Ollama);

        // Anything in the environment that names a service wins, and the fallback is not asked.
        for pairs in [
            &[("ANTHROPIC_API_KEY", "a")][..],
            &[("OPENDIVE_PROVIDER", "anthropic")][..],
            &[("OPENDIVE_BASE_URL", "https://api.anthropic.com/v1")][..],
        ] {
            let asked = std::cell::Cell::new(false);
            let cfg = ProviderConfig::from_lookup_or(env(pairs), || {
                asked.set(true);
                Some(Service::Groq)
            });
            assert_eq!(cfg.service, Service::Anthropic, "{pairs:?}");
            assert!(!asked.get(), "{pairs:?}");
        }
        let cfg = ProviderConfig::from_lookup_or(env(&[("OPENDIVE_API_KEY", "k")]), || {
            Some(Service::Groq)
        });
        assert_eq!(cfg.service, Service::OpenAi);
    }

    #[test]
    fn keys_pick_the_service_in_order() {
        let cfg =
            ProviderConfig::from_lookup(env(&[("GROQ_API_KEY", "g"), ("ANTHROPIC_API_KEY", "a")]));
        assert_eq!(cfg.service, Service::Anthropic);
        assert_eq!(cfg.api_key, "a");
        assert_eq!(cfg.wire(), ProviderKind::Anthropic);

        let cfg = ProviderConfig::from_lookup(env(&[("GROQ_API_KEY", "g")]));
        assert_eq!(cfg.service, Service::Groq);
        assert_eq!(cfg.base_url, "https://api.groq.com/openai/v1");
        assert_eq!(cfg.api_key, "g");

        let cfg = ProviderConfig::from_lookup(env(&[("GOOGLE_API_KEY", "x")]));
        assert_eq!(cfg.service, Service::Gemini);
    }

    #[test]
    fn explicit_variables_win() {
        let cfg = ProviderConfig::from_lookup(env(&[
            ("OPENAI_API_KEY", "o"),
            ("OPENROUTER_API_KEY", "r"),
            ("OPENDIVE_PROVIDER", "OpenRouter"),
            ("OPENDIVE_MODEL", "google/gemini-4-hydrogen"),
            ("OPENDIVE_VISION", "0"),
            ("OPENDIVE_SPEED", "balanced"),
        ]));
        assert_eq!(cfg.service, Service::OpenRouter);
        assert_eq!(cfg.api_key, "r");
        assert_eq!(cfg.model, "google/gemini-4-hydrogen");
        assert_eq!(cfg.vision, Some(false));
        assert_eq!(cfg.speed, Speed::Balanced);

        let cfg = ProviderConfig::from_lookup(env(&[
            ("OPENDIVE_BASE_URL", "http://localhost:1234/v1"),
            ("OPENDIVE_API_KEY", "k"),
        ]));
        assert_eq!(cfg.service, Service::LmStudio);
        assert_eq!(cfg.api_key, "k");

        let cfg = ProviderConfig::from_lookup(env(&[
            ("OPENDIVE_BASE_URL", "https://llm.example.com/v1"),
            ("OPENDIVE_MODEL", "m"),
        ]));
        assert_eq!(cfg.service, Service::Custom);
        assert_eq!(
            cfg.resolve().unwrap().base_url,
            "https://llm.example.com/v1"
        );
    }

    #[test]
    fn azure_and_ollama_helpers() {
        let cfg = ProviderConfig::from_lookup(env(&[
            ("AZURE_OPENAI_API_KEY", "k"),
            ("AZURE_OPENAI_ENDPOINT", "https://res.openai.azure.com/"),
            ("AZURE_OPENAI_DEPLOYMENT", "my-deploy"),
        ]));
        assert_eq!(cfg.service, Service::Azure);
        assert_eq!(cfg.base_url, "https://res.openai.azure.com/openai/v1");
        assert_eq!(cfg.model, "my-deploy");
        assert_eq!(cfg.resolve().unwrap().quirks.auth, AuthStyle::ApiKeyHeader);

        assert_eq!(ollama_base_url("0.0.0.0"), "http://127.0.0.1:11434/v1");
        assert_eq!(
            ollama_base_url("box.local:9999"),
            "http://box.local:9999/v1"
        );
        assert_eq!(
            ollama_base_url("https://ollama.example.com"),
            "https://ollama.example.com/v1"
        );
        assert_eq!(
            anthropic_base_url("https://gw.example.com"),
            "https://gw.example.com/v1"
        );
    }

    #[test]
    fn anthropic_auth_token_is_sent_as_bearer() {
        let cfg = ProviderConfig::from_lookup(env(&[("ANTHROPIC_AUTH_TOKEN", "tok")]));
        assert_eq!(cfg.service, Service::Anthropic);
        assert_eq!(cfg.resolve().unwrap().quirks.auth, AuthStyle::Bearer);
        let cfg = ProviderConfig::from_lookup(env(&[("ANTHROPIC_API_KEY", "key")]));
        assert_eq!(cfg.resolve().unwrap().quirks.auth, AuthStyle::XApiKey);
    }

    #[test]
    fn every_preset_resolves_or_says_what_is_missing() {
        for service in Service::all() {
            let cfg = ProviderConfig::preset(service);
            match cfg.resolve() {
                Ok(r) => {
                    assert_eq!(r.service, service);
                    assert!(!r.base_url.ends_with('/'));
                }
                Err(e) => {
                    let text = e.to_string();
                    assert!(
                        matches!(service, Service::Azure | Service::Custom),
                        "{service:?}: {text}"
                    );
                    assert!(text.contains("OPENDIVE_"), "{text}");
                }
            }
            assert_eq!(
                ProviderConfig::named(service.name()).unwrap().service,
                service
            );
        }
    }

    #[test]
    fn serde_round_trip_and_minimal_form() {
        let cfg: ProviderConfig =
            serde_json::from_str(r#"{"service":"groq","api_key":"k"}"#).unwrap();
        let r = cfg.resolve().unwrap();
        assert_eq!(r.base_url, "https://api.groq.com/openai/v1");
        assert_eq!(r.model, "openai/gpt-oss-20b");
        assert_eq!(
            r.quirks.max_tokens_field,
            MaxTokensField::MaxCompletionTokens
        );

        let full = ProviderConfig::preset(Service::OpenAi)
            .with_api_key("secret")
            .with_header("x-test", "1")
            .with_body_field("service_tier", serde_json::json!("fast"));
        let text = serde_json::to_string(&full).unwrap();
        let back: ProviderConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(back, full);
        assert!(text.contains("\"kind\":\"openai-compat\""));
        assert!(!format!("{full:?}").contains("secret"));

        let custom: ProviderConfig = serde_json::from_str(
            r#"{"kind":"anthropic","service":"custom","base_url":"https://gw.example.com/v1","model":"m","quirks":{"temperature":true,"auth":"bearer"}}"#,
        )
        .unwrap();
        let r = custom.resolve().unwrap();
        assert_eq!(r.kind, ProviderKind::Anthropic);
        assert!(r.quirks.temperature);
        assert_eq!(r.quirks.auth, AuthStyle::Bearer);
    }

    #[test]
    fn vision_follows_the_model_unless_set() {
        // The default model's ability.
        assert!(ProviderConfig::preset(Service::OpenRouter).effective_vision());
        assert!(!ProviderConfig::preset(Service::Groq).effective_vision());
        // Another model on a service with text-only models: not assumed.
        assert!(!ProviderConfig::preset(Service::OpenRouter)
            .with_model("z-ai/glm-5.3")
            .effective_vision());
        // Services whose current models all read images.
        assert!(ProviderConfig::preset(Service::Anthropic)
            .with_model("claude-opus-5-5")
            .effective_vision());
        assert!(ProviderConfig::preset(Service::OpenAi)
            .with_model("gpt-6-luna")
            .effective_vision());
        // An explicit setting always wins.
        assert!(ProviderConfig::preset(Service::Groq)
            .with_vision(true)
            .effective_vision());
        assert!(!ProviderConfig::preset(Service::Anthropic)
            .with_vision(false)
            .effective_vision());
        assert!(!ProviderConfig::preset(Service::Ollama).effective_vision());
    }

    #[test]
    fn url_helpers() {
        assert_eq!(
            url_host("https://user:pw@API.OpenAI.com:443/v1?x=1"),
            "api.openai.com"
        );
        assert_eq!(url_host("http://[::1]:8080/v1"), "::1");
        assert!(is_loopback("http://127.0.0.1:11434/v1"));
        assert!(is_loopback("http://localhost:1234"));
        assert!(!is_loopback("https://api.openai.com/v1"));
        assert_eq!(
            service_for_url("https://my.openai.azure.com/openai/v1"),
            Service::Azure
        );
        assert_eq!(
            service_for_url("http://127.0.0.1:8080/v1"),
            Service::LlamaCpp
        );
    }
}
