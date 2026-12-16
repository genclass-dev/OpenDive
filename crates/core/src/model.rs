// The contract every model provider implements. A provider turns a request into a stream of
// text pieces. Nothing about screens or actions lives here: any model that can read text and
// write text can drive OpenDive.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::error::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatRole {
    User,
    Assistant,
}

#[derive(Clone, Debug)]
pub enum Part {
    Text(String),
    /// An encoded image (JPEG or PNG). Providers without vision drop it.
    Image {
        mime: &'static str,
        data: Arc<Vec<u8>>,
    },
}

#[derive(Clone, Debug)]
pub struct Message {
    pub role: ChatRole,
    pub parts: Vec<Part>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            parts: vec![Part::Text(text.into())],
        }
    }
    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            parts: vec![Part::Text(text.into())],
        }
    }
    /// All text parts joined.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for p in &self.parts {
            if let Part::Text(t) = p {
                out.push_str(t);
            }
        }
        out
    }
}

#[derive(Clone, Debug)]
pub struct ModelRequest {
    /// Fixed instructions. Identical on every turn of a session, so providers can cache it.
    pub system: String,
    /// The conversation so far. Only ever grows at the end within a session (until history is
    /// trimmed), so a provider can cache the prefix.
    pub messages: Vec<Message>,
    pub max_tokens: u32,
    pub temperature: f32,
}

/// What a finished stream reports.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModelStats {
    pub input_tokens: u32,
    pub cached_input_tokens: u32,
    pub output_tokens: u32,
}

#[async_trait]
pub trait ModelProvider: Send + Sync + 'static {
    /// Short name for logs and the UI, for example "openai:gpt-x" or "ollama:qwen".
    fn id(&self) -> String;

    /// Whether image parts are sent to the model.
    fn supports_vision(&self) -> bool;

    /// Stream the reply. Send each text piece to `out` the moment it arrives. Stop as soon as
    /// `cancel` fires (close the connection so the provider stops generating) and return
    /// whatever statistics are known. Opening the connection early is encouraged: `warm` is
    /// called when a session starts.
    async fn stream(
        &self,
        req: ModelRequest,
        out: UnboundedSender<String>,
        cancel: CancellationToken,
    ) -> Result<ModelStats>;

    /// Open connections ahead of the first request. Optional.
    async fn warm(&self) {}
}
