// Crate root of opendive-model: module list, re-exports and the `build` entry point.
//
// Role: the only surface other crates use. `build` turns a `ProviderConfig` into a
// `ModelProvider`; everything else here is a re-export.
// Invariants: nothing in this crate panics on a network or OS failure (errors come back as
// `opendive_core::Error`); no key is ever logged or put in an error message.

//! opendive-model: the model providers of OpenDive.
//!
//! Three implementations of `opendive_core::model::ModelProvider`:
//! - [`OpenAiCompat`]: the OpenAI-style chat completions endpoint, for OpenAI, OpenRouter,
//!   Groq, Cerebras, Together, Fireworks, DeepSeek, Mistral, xAI, Gemini, Azure OpenAI and
//!   local servers (Ollama, LM Studio, llama.cpp, vLLM).
//! - [`Anthropic`]: the Messages API with prompt caching.
//! - [`Mock`]: a scripted provider for tests and benchmarks.
//!
//! [`ProviderConfig`] says which one to use and how; [`build`] turns it into a provider.
//!
//! ```no_run
//! # async fn demo() -> opendive_core::Result<()> {
//! use opendive_core::model::{Message, ModelRequest};
//! let provider = opendive_model::build(&opendive_model::ProviderConfig::from_env())?;
//! provider.warm().await;
//! let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
//! let cancel = tokio_util::sync::CancellationToken::new();
//! let req = ModelRequest {
//!     system: "Answer in one word.".into(),
//!     messages: vec![Message::user("Hello")],
//!     max_tokens: 64,
//!     temperature: 0.0,
//! };
//! let reader = tokio::spawn(async move { while let Some(piece) = rx.recv().await { print!("{piece}"); } });
//! let stats = provider.stream(req, tx, cancel).await?;
//! reader.await.ok();
//! println!("\n{} tokens out", stats.output_tokens);
//! # Ok(()) }
//! ```

use std::sync::Arc;
use std::time::Duration;

use opendive_core::model::ModelProvider;
use opendive_core::Result;

pub mod anthropic;
pub mod config;
pub mod defaults;
mod http;
pub mod mock;
pub mod openai;
pub mod sse;

pub use anthropic::Anthropic;
pub use config::{
    AuthStyle, MaxTokensField, ProviderConfig, ProviderKind, QuirkOverrides, Quirks, Service, Speed,
};
pub use defaults::{ServiceInfo, CHECKED as DEFAULTS_CHECKED, SERVICES};
pub use http::Probe;
pub use mock::{Mock, MockReply, RecordedRequest};
pub use openai::OpenAiCompat;

/// Build the provider a configuration describes.
///
/// No network traffic happens here; call `warm()` on the result to open the connection ahead
/// of the first request. Errors are configuration problems (no base URL, no model for a
/// service without a default, a header that cannot be sent), reported as `Error::Model`.
pub fn build(cfg: &ProviderConfig) -> Result<Arc<dyn ModelProvider>> {
    Ok(match cfg.wire() {
        ProviderKind::OpenAiCompat => Arc::new(OpenAiCompat::new(cfg)?),
        ProviderKind::Anthropic => Arc::new(Anthropic::new(cfg)?),
        ProviderKind::Mock => Arc::new(mock_from_config(cfg)),
    })
}

/// Open the connection to the configured service with one empty request and report the
/// negotiated protocol and the time it took. Sends no prompt and needs no valid key; useful
/// for a "test connection" button and for checking that HTTP/2 is in use.
pub async fn probe(cfg: &ProviderConfig) -> Result<Probe> {
    match cfg.wire() {
        ProviderKind::OpenAiCompat => OpenAiCompat::new(cfg)?.probe().await,
        ProviderKind::Anthropic => Anthropic::new(cfg)?.probe().await,
        ProviderKind::Mock => Ok(Probe {
            http_version: "none".to_string(),
            status: 200,
            micros: 0,
        }),
    }
}

/// A mock from a configuration: `extra_body.replies` is a list of reply texts (default: one
/// reply, "done"), played over and over; `extra_body.first_delay_ms`, `piece_delay_ms` and
/// `piece_chars` shape the stream.
fn mock_from_config(cfg: &ProviderConfig) -> Mock {
    let num = |key: &str| cfg.extra_body.get(key).and_then(|v| v.as_u64());
    let first = Duration::from_millis(num("first_delay_ms").unwrap_or(0));
    let between = Duration::from_millis(num("piece_delay_ms").unwrap_or(0));
    let piece_chars = num("piece_chars").unwrap_or(16) as usize;
    let texts: Vec<String> = cfg
        .extra_body
        .get("replies")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| vec!["done".to_string()]);
    let replies = texts
        .iter()
        .map(|t| MockReply::chunked(t, piece_chars).with_delays(first, between))
        .collect();
    let name = if cfg.model.trim().is_empty() {
        "script"
    } else {
        cfg.model.trim()
    };
    Mock::repeating(replies)
        .vision(cfg.vision.unwrap_or(false))
        .named(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_core::Error;

    #[test]
    fn build_picks_the_wire_format() {
        let p = build(&ProviderConfig::preset(Service::Groq).with_api_key("k")).unwrap();
        assert_eq!(p.id(), "groq:openai/gpt-oss-20b");
        assert!(!p.supports_vision());
        let p = build(&ProviderConfig::preset(Service::Anthropic).with_api_key("k")).unwrap();
        assert_eq!(p.id(), "anthropic:claude-haiku-5-5");
        assert!(p.supports_vision());
        let p = build(&ProviderConfig::preset(Service::Ollama)).unwrap();
        assert_eq!(p.id(), "ollama:auto");
        let p = build(&ProviderConfig::preset(Service::Mock)).unwrap();
        assert_eq!(p.id(), "mock:script");
        // A model the user chose is not assumed to read images where some models cannot.
        let p = build(
            &ProviderConfig::preset(Service::OpenRouter)
                .with_api_key("k")
                .with_model("z-ai/glm-5.3"),
        )
        .unwrap();
        assert!(!p.supports_vision());
    }

    #[test]
    fn build_reports_what_is_missing() {
        let err = build(&ProviderConfig::preset(Service::Azure).with_api_key("k"))
            .err()
            .unwrap();
        assert!(
            matches!(&err, Error::Model(m) if m.contains("AZURE_OPENAI_ENDPOINT")),
            "{err}"
        );
        let err = build(&ProviderConfig::custom("llm.example.com/v1").with_model("m"))
            .err()
            .unwrap();
        assert!(
            matches!(&err, Error::Model(m) if m.contains("http://")),
            "{err}"
        );
        let err = build(&ProviderConfig::preset(Service::OpenAi).with_api_key("bad\nkey"))
            .err()
            .unwrap();
        assert!(
            matches!(&err, Error::Model(m) if m.contains("API key") && !m.contains("bad")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn mock_from_configuration_streams_its_replies() {
        let cfg = ProviderConfig::preset(Service::Mock)
            .with_body_field("replies", serde_json::json!(["click 1", "done"]))
            .with_body_field("piece_chars", serde_json::json!(3));
        let p = build(&cfg).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let req = opendive_core::model::ModelRequest {
            system: String::new(),
            messages: vec![opendive_core::model::Message::user("go")],
            max_tokens: 10,
            temperature: 0.0,
        };
        p.stream(req, tx, tokio_util::sync::CancellationToken::new())
            .await
            .unwrap();
        let mut pieces = Vec::new();
        while let Ok(piece) = rx.try_recv() {
            pieces.push(piece);
        }
        assert_eq!(pieces, vec!["cli", "ck ", "1"]);
    }
}
