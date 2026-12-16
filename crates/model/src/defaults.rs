// The one table of services: default base URL, default model, key variables and quirks.
//
// Role: everything OpenDive assumes about a service lives here, so it can be reviewed and
// updated in one place. Nothing in this table is required: `ProviderConfig` overrides every
// field, and the request code corrects itself when a server rejects an optional field.
// Invariants:
// - A model id is only listed when it was read from the vendor's own documentation (or, for
//   OpenRouter, from its public model list) on the date in `CHECKED`. Where no id could be
//   confirmed the default is empty and the provider asks the server (`discover_model`) or
//   reports that a model must be configured.
// - Local servers never get a hard-coded model: they serve whatever the user loaded.

use serde_json::{json, Map, Value};

use crate::config::{AuthStyle, MaxTokensField, ProviderKind, Quirks, Service};

/// The date the model ids and request fields below were checked against the vendors' pages.
pub const CHECKED: &str = "2026-12-15";

/// What OpenDive assumes about one service.
#[derive(Clone, Debug)]
pub struct ServiceInfo {
    pub service: Service,
    /// The name used in configuration files, `OPENDIVE_PROVIDER` and provider ids.
    pub name: &'static str,
    pub kind: ProviderKind,
    /// Base URL without a trailing slash; the endpoint path is appended to it.
    pub base_url: &'static str,
    /// Default model id; empty when the server is asked or the user must choose.
    pub model: &'static str,
    /// Where the model id was read.
    pub model_source: &'static str,
    /// Environment variables that may hold the key, in order of preference.
    pub key_env: &'static [&'static str],
    /// Whether the default model reads images.
    pub vision: bool,
    /// Whether every current chat model of the service reads images, so that a model the
    /// user picks can be assumed to as well.
    pub vision_all: bool,
    /// Whether the service runs on this computer (no key, no proxy, model discovery).
    pub local: bool,
}

/// Every service with a preset, in the order `ProviderConfig::from_env` looks for keys.
pub const SERVICES: &[ServiceInfo] = &[
    ServiceInfo {
        service: Service::OpenAi,
        name: "openai",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.openai.com/v1",
        model: "gpt-6.1-terra",
        model_source: "developers.openai.com/api/docs/models (\"A fast, efficient model for visual reasoning, precise computer use\")",
        key_env: &["OPENAI_API_KEY"],
        vision: true,
        vision_all: true,
        local: false,
    },
    ServiceInfo {
        service: Service::Anthropic,
        name: "anthropic",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com/v1",
        model: "claude-haiku-5-5",
        model_source: "platform.claude.com/docs/en/about-claude/models/overview (the fastest current model)",
        key_env: &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"],
        vision: true,
        vision_all: true,
        local: false,
    },
    ServiceInfo {
        service: Service::OpenRouter,
        name: "openrouter",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://openrouter.ai/api/v1",
        model: "openai/gpt-6.1-terra",
        model_source: "openrouter.ai/api/v1/models (id present, image input listed)",
        key_env: &["OPENROUTER_API_KEY"],
        vision: true,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Groq,
        name: "groq",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.groq.com/openai/v1",
        model: "openai/gpt-oss-20b",
        model_source: "console.groq.com/docs/models (production, listed at 1000 tokens per second)",
        key_env: &["GROQ_API_KEY"],
        vision: false,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Cerebras,
        name: "cerebras",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.cerebras.ai/v1",
        model: "gpt-oss-120b",
        model_source: "inference-docs.cerebras.ai/models/overview (production, about 3000 tokens per second)",
        key_env: &["CEREBRAS_API_KEY"],
        vision: false,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Gemini,
        name: "gemini",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        model: "gemini-4-hydrogen",
        model_source: "aistudio.google.com/docs/openai (the model in the OpenAI-compatibility examples)",
        key_env: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        vision: true,
        vision_all: true,
        local: false,
    },
    ServiceInfo {
        service: Service::Xai,
        name: "xai",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.x.ai/v1",
        model: "grok-4.7",
        model_source: "docs.grok.com/docs/tutorial (the model in the quickstart; no model is labelled fast there)",
        key_env: &["XAI_API_KEY"],
        vision: true,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Mistral,
        name: "mistral",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.mistral.ai/v1",
        model: "mistral-small-latest",
        model_source: "docs.mistral.ai/models/model-cards/mistral-small-4-0-26-03 (API names mistral-small-2603 and mistral-small-latest)",
        key_env: &["MISTRAL_API_KEY"],
        vision: true,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::DeepSeek,
        name: "deepseek",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.deepseek.com",
        model: "deepseek-flash",
        model_source: "api-docs.deepseek.com (current ids: deepseek-flash, deepseek-v4-pro)",
        key_env: &["DEEPSEEK_API_KEY"],
        vision: false,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Together,
        name: "together",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.together.xyz/v1",
        model: "zai-org/GLM-5.3-Flash",
        model_source: "docs.together.ai/docs/serverless-models (chat table; not in its vision table)",
        key_env: &["TOGETHER_API_KEY"],
        vision: false,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Fireworks,
        name: "fireworks",
        kind: ProviderKind::OpenAiCompat,
        base_url: "https://api.fireworks.ai/inference/v1",
        model: "accounts/fireworks/models/glm-5p3-flash",
        model_source: "docs.fireworks.ai/getting-started/quickstart (the model in the chat and streaming examples)",
        key_env: &["FIREWORKS_API_KEY"],
        vision: false,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Azure,
        name: "azure",
        kind: ProviderKind::OpenAiCompat,
        // The v1 route: https://YOUR-RESOURCE-NAME.openai.azure.com/openai/v1 . The resource
        // name is the user's, so there is no default; the model is the deployment name.
        base_url: "",
        model: "",
        model_source: "learn.microsoft.com/azure/foundry/openai/api-version-lifecycle (the model is your deployment name)",
        key_env: &["AZURE_OPENAI_API_KEY"],
        vision: true,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Ollama,
        name: "ollama",
        kind: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:11434/v1",
        model: "",
        model_source: "asked from the server (GET /v1/models)",
        key_env: &["OLLAMA_API_KEY"],
        vision: false,
        vision_all: false,
        local: true,
    },
    ServiceInfo {
        service: Service::LmStudio,
        name: "lmstudio",
        kind: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:1234/v1",
        model: "",
        model_source: "asked from the server (GET /v1/models)",
        key_env: &["LMSTUDIO_API_KEY", "LM_API_TOKEN"],
        vision: false,
        vision_all: false,
        local: true,
    },
    ServiceInfo {
        service: Service::LlamaCpp,
        name: "llamacpp",
        kind: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:8080/v1",
        model: "",
        model_source: "asked from the server (GET /v1/models)",
        key_env: &["LLAMA_API_KEY"],
        vision: false,
        vision_all: false,
        local: true,
    },
    ServiceInfo {
        service: Service::Vllm,
        name: "vllm",
        kind: ProviderKind::OpenAiCompat,
        base_url: "http://127.0.0.1:8000/v1",
        model: "",
        model_source: "asked from the server (GET /v1/models)",
        key_env: &["VLLM_API_KEY"],
        vision: false,
        vision_all: false,
        local: true,
    },
    ServiceInfo {
        service: Service::Custom,
        name: "custom",
        kind: ProviderKind::OpenAiCompat,
        base_url: "",
        model: "",
        model_source: "asked from the server (GET /models) when not configured",
        key_env: &[],
        vision: false,
        vision_all: false,
        local: false,
    },
    ServiceInfo {
        service: Service::Mock,
        name: "mock",
        kind: ProviderKind::Mock,
        base_url: "",
        model: "script",
        model_source: "built in",
        key_env: &[],
        vision: false,
        vision_all: false,
        local: true,
    },
];

/// The table row of a service.
pub fn info(service: Service) -> &'static ServiceInfo {
    SERVICES
        .iter()
        .find(|s| s.service == service)
        .unwrap_or(&SERVICES[SERVICES.len() - 2])
}

/// The table row with this name. Accepts a few common spellings.
pub fn info_by_name(name: &str) -> Option<&'static ServiceInfo> {
    let n = name
        .trim()
        .to_ascii_lowercase()
        .replace(['-', '_', ' ', '.'], "");
    let canonical = match n.as_str() {
        "openaicompat" | "openaicompatible" | "compat" | "other" => "custom",
        "claude" => "anthropic",
        "google" | "googleai" | "aistudio" => "gemini",
        "grok" | "x" => "xai",
        "azureopenai" | "foundry" => "azure",
        "lms" => "lmstudio",
        "llamaserver" | "llama" => "llamacpp",
        "togetherai" => "together",
        "fireworksai" => "fireworks",
        "mistralai" => "mistral",
        other => other,
    };
    SERVICES.iter().find(|s| s.name == canonical)
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// The request quirks of a service. `model` matters where one service serves model families
/// with different fields.
pub fn quirks(service: Service, model: &str) -> Quirks {
    let model_lc = model.to_ascii_lowercase();
    let mut q = Quirks {
        max_tokens_field: MaxTokensField::MaxTokens,
        temperature: true,
        stream_usage: true,
        fast_body: Map::new(),
        auth: AuthStyle::Bearer,
        discover_model: false,
        strip_think: true,
    };
    match service {
        Service::OpenAi => {
            // developers.openai.com chat completions reference: max_tokens is deprecated in
            // favour of max_completion_tokens; reasoning_effort accepts none, minimal, low,
            // medium, high, xhigh, max (not every model takes every value: the request code
            // steps down none -> minimal -> low when a model rejects one). The current models
            // are reasoning models, which may reject a temperature other than the default.
            q.max_tokens_field = MaxTokensField::MaxCompletionTokens;
            q.temperature = false;
            q.fast_body = obj(json!({ "reasoning_effort": "none" }));
        }
        Service::Azure => {
            // v1 route: OpenAI request shape, the key goes in the `api-key` header.
            q.max_tokens_field = MaxTokensField::MaxCompletionTokens;
            q.temperature = false;
            q.auth = AuthStyle::ApiKeyHeader;
            q.fast_body = obj(json!({ "reasoning_effort": "none" }));
        }
        Service::OpenRouter => {
            // openrouter.ai reasoning guide: reasoning.effort "none" turns reasoning off;
            // "exclude" keeps reasoning text out of the stream. Usage arrives in the last
            // chunk without asking.
            q.fast_body = obj(json!({ "reasoning": { "effort": "none", "exclude": true } }));
        }
        Service::Groq => {
            // console.groq.com/docs/reasoning: gpt-oss takes low/medium/high; qwen takes
            // none/default/...; reasoning_format "hidden" keeps reasoning out of the content
            // (it does not apply to gpt-oss, which never puts reasoning in the content).
            q.max_tokens_field = MaxTokensField::MaxCompletionTokens;
            if model_lc.contains("gpt-oss") {
                q.fast_body = obj(json!({ "reasoning_effort": "low" }));
            } else if model_lc.contains("qwen") {
                q.fast_body =
                    obj(json!({ "reasoning_effort": "none", "reasoning_format": "hidden" }));
            }
        }
        Service::Cerebras => {
            q.max_tokens_field = MaxTokensField::MaxCompletionTokens;
            if model_lc.contains("gpt-oss") {
                q.fast_body = obj(json!({ "reasoning_effort": "low" }));
            }
        }
        Service::Gemini => {
            // aistudio.google.com/docs/openai: thinking cannot be turned off on Gemini 3 and
            // 4; "minimal" is the lowest value ("none" exists only on 2.5 models).
            let effort = if model_lc.contains("gemini-2.5") {
                "none"
            } else {
                "minimal"
            };
            q.fast_body = obj(json!({ "reasoning_effort": effort }));
        }
        Service::DeepSeek => {
            // api-docs.deepseek.com/guides/thinking_mode: thinking is on by default.
            q.fast_body = obj(json!({ "thinking": { "type": "disabled" } }));
        }
        Service::Mistral => {
            // docs.mistral.ai/api/endpoint/chat: reasoning_effort accepts none ... max.
            q.fast_body = obj(json!({ "reasoning_effort": "none" }));
        }
        Service::Xai | Service::Together | Service::Fireworks => {}
        Service::Ollama => {
            // docs.ollama.com/api/openai-compatibility: reasoning_effort "none" turns thinking
            // off where the model allows it; max_tokens is the documented field.
            q.discover_model = true;
            q.fast_body = obj(json!({ "reasoning_effort": "none" }));
        }
        Service::LlamaCpp | Service::Vllm => {
            // Both pass chat_template_kwargs to the model's chat template; Qwen-style
            // templates read enable_thinking.
            q.discover_model = true;
            q.fast_body = obj(json!({ "chat_template_kwargs": { "enable_thinking": false } }));
        }
        Service::LmStudio | Service::Custom => {
            q.discover_model = true;
        }
        Service::Anthropic => {
            // Messages API, version 2026-10-21: sampling parameters are rejected, the key
            // goes in `x-api-key`. Effort and thinking are chosen per model in anthropic.rs.
            q.temperature = false;
            q.auth = AuthStyle::XApiKey;
            q.strip_think = false;
        }
        Service::Mock => {
            q.auth = AuthStyle::None;
        }
    }
    q
}
