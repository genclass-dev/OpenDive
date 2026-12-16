// Choosing the recogniser from plain settings.
// Invariants: streaming is used only where the service is known to offer it (today the
// OpenAI Realtime API at its own address); every other OpenAI-compatible server gets the
// upload recogniser, which all of them have. The key goes nowhere but into the recogniser.

use std::sync::Arc;

use crate::batch::{Batch, BatchConfig};
use crate::realtime::{Realtime, RealtimeConfig};
use crate::stt::{Paired, Transcriber};

/// Where speech is recognised, and how.
#[derive(Clone, PartialEq, Eq)]
pub struct Recogniser {
    /// API root of an OpenAI-compatible service, without the endpoint path.
    pub base_url: String,
    /// Empty for servers that need none.
    pub key: String,
    /// The model recordings are uploaded to (`{base_url}/audio/transcriptions`).
    pub model: String,
    /// Recognise while the person is still speaking, where the service offers it.
    pub streaming: bool,
    /// With streaming: also upload the finished recording, so that the words are settled by
    /// whichever recogniser answers first.
    pub double_check: bool,
    /// Language code such as "en". Empty: the recogniser tells.
    pub language: String,
}

impl std::fmt::Debug for Recogniser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recogniser")
            .field("base_url", &self.base_url)
            .field("key", &if self.key.is_empty() { "" } else { "<set>" })
            .field("model", &self.model)
            .field("streaming", &self.streaming)
            .field("double_check", &self.double_check)
            .field("language", &self.language)
            .finish()
    }
}

/// The streaming address for `base_url`, when that service is known to have one.
pub fn streaming_url(base_url: &str) -> Option<String> {
    let base = base_url.trim().trim_end_matches('/');
    let rest = base.strip_prefix("https://")?;
    let host = rest.split('/').next().unwrap_or("");
    if host != "api.openai.com" {
        return None;
    }
    Some(format!("wss://{rest}/realtime?intent=transcription"))
}

impl Recogniser {
    /// Whether words will arrive while the person is still speaking.
    pub fn streams(&self) -> bool {
        self.streaming && streaming_url(&self.base_url).is_some()
    }

    /// How it recognises, in a few words for a status line.
    pub fn describe(&self) -> String {
        if !self.streams() {
            return format!("{}, uploaded when you stop", self.model);
        }
        let live = RealtimeConfig::openai("").model;
        if self.double_check {
            format!("{live} as you speak, checked by {}", self.model)
        } else {
            format!("{live} as you speak")
        }
    }

    /// Build it. Nothing is sent until it is warmed or used.
    pub fn build(&self) -> Arc<dyn Transcriber> {
        let upload = Batch::new(BatchConfig {
            base_url: self.base_url.trim_end_matches('/').to_string(),
            key: self.key.clone(),
            model: self.model.clone(),
            language: self.language.clone(),
            prompt: String::new(),
        });
        let url = match streaming_url(&self.base_url) {
            Some(url) if self.streaming => url,
            _ => return Arc::new(upload),
        };
        let mut rt = RealtimeConfig::openai(&self.key);
        rt.url = url;
        rt.language = self.language.clone();
        Arc::new(Paired {
            first: Arc::new(Realtime::new(rt)),
            second: Arc::new(upload),
            race: self.double_check,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openai() -> Recogniser {
        Recogniser {
            base_url: "https://api.openai.com/v1".into(),
            key: "k".into(),
            model: "gpt-transcribe".into(),
            streaming: true,
            double_check: true,
            language: String::new(),
        }
    }

    #[test]
    fn the_status_line_says_how_speech_is_recognised() {
        let mut r = openai();
        assert!(r
            .describe()
            .ends_with("as you speak, checked by gpt-transcribe"));
        r.double_check = false;
        assert!(r.describe().ends_with("as you speak"));
        r.base_url = "https://api.groq.com/openai/v1".into();
        r.model = "whisper-large-v3-turbo".into();
        assert_eq!(
            r.describe(),
            "whisper-large-v3-turbo, uploaded when you stop"
        );
    }

    #[test]
    fn streaming_only_where_the_service_has_it() {
        assert_eq!(
            streaming_url("https://api.openai.com/v1/").as_deref(),
            Some("wss://api.openai.com/v1/realtime?intent=transcription")
        );
        assert_eq!(streaming_url("https://api.groq.com/openai/v1"), None);
        assert_eq!(streaming_url("http://127.0.0.1:8080/v1"), None);
        assert_eq!(
            streaming_url("https://api.openai.com.evil.example/v1"),
            None
        );
        assert!(openai().streams());
        assert!(openai().build().streams());
        let mut off = openai();
        off.streaming = false;
        assert!(!off.streams());
        assert!(!off.build().streams());
        let mut groq = openai();
        groq.base_url = "https://api.groq.com/openai/v1".into();
        assert!(!groq.build().streams());
    }

    #[test]
    fn the_key_is_not_printed() {
        let mut r = openai();
        r.key = "sk-secret".into();
        assert!(!format!("{r:?}").contains("secret"));
    }
}
