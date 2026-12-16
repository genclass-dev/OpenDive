// The plain recogniser: the whole recording is uploaded when the speaker is done, to any
// OpenAI-compatible `/audio/transcriptions` endpoint (OpenAI, Groq, a local server). No text
// arrives while speaking, so nothing can start early; it is the path that works everywhere.
// Invariant: the key is sent only in the Authorization header and never appears in an error.

use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::stt::{SttEvent, Transcriber, Utterance};
use crate::vad::Vad;

#[derive(Clone, Debug)]
pub struct BatchConfig {
    /// For example `https://api.openai.com/v1`.
    pub base_url: String,
    pub key: String,
    pub model: String,
    pub language: String,
    pub prompt: String,
}

pub struct Batch {
    cfg: BatchConfig,
    http: reqwest::Client,
}

impl Batch {
    pub fn new(cfg: BatchConfig) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_default();
        Self { cfg, http }
    }

    fn url(&self) -> String {
        format!(
            "{}/audio/transcriptions",
            self.cfg.base_url.trim_end_matches('/')
        )
    }
}

#[async_trait]
impl Transcriber for Batch {
    fn name(&self) -> String {
        format!("{} (upload)", self.cfg.model)
    }

    fn streams(&self) -> bool {
        false
    }

    async fn warm(&self) {
        // Any answer will do: the point is an open connection.
        let mut req = self.http.head(self.url());
        if !self.cfg.key.is_empty() {
            req = req.bearer_auth(&self.cfg.key);
        }
        let _ = req.send().await;
    }

    fn begin(&self, events: mpsc::UnboundedSender<SttEvent>) -> Box<dyn Utterance> {
        Box::new(Recording {
            cfg: self.cfg.clone(),
            http: self.http.clone(),
            url: self.url(),
            events: Some(events),
            samples: Vec::new(),
            vad: Vad::new(),
        })
    }
}

struct Recording {
    cfg: BatchConfig,
    http: reqwest::Client,
    url: String,
    events: Option<mpsc::UnboundedSender<SttEvent>>,
    samples: Vec<i16>,
    vad: Vad,
}

impl Utterance for Recording {
    fn push(&mut self, samples: &[i16]) {
        if self.events.is_some() {
            self.vad.push(samples);
            self.samples.extend_from_slice(samples);
        }
    }

    fn finish(&mut self) {
        let Some(events) = self.events.take() else {
            return;
        };
        if !self.vad.heard_speech() {
            // Silence is never uploaded: recognisers invent words for it.
            let _ = events.send(SttEvent::Final(String::new()));
            return;
        }
        let wav = crate::audio::wav(&std::mem::take(&mut self.samples));
        let cfg = self.cfg.clone();
        let http = self.http.clone();
        let url = self.url.clone();
        tokio::spawn(async move {
            let ev = match upload(&http, &url, &cfg, wav).await {
                Ok(text) => SttEvent::Final(text),
                Err(e) => SttEvent::Error(e),
            };
            let _ = events.send(ev);
        });
    }

    fn cancel(&mut self) {
        self.events = None;
        self.samples.clear();
    }
}

async fn upload(
    http: &reqwest::Client,
    url: &str,
    cfg: &BatchConfig,
    wav: Vec<u8>,
) -> Result<String, String> {
    let file = reqwest::multipart::Part::bytes(wav)
        .file_name("speech.wav")
        .mime_str("audio/wav")
        .map_err(|_| "cannot pack the recording".to_string())?;
    let mut form = reqwest::multipart::Form::new()
        .text("model", cfg.model.clone())
        .text("response_format", "json")
        .part("file", file);
    if !cfg.language.is_empty() {
        form = form.text("language", cfg.language.clone());
    }
    if !cfg.prompt.is_empty() {
        form = form.text("prompt", cfg.prompt.clone());
    }
    let mut req = http.post(url).multipart(form);
    if !cfg.key.is_empty() {
        req = req.bearer_auth(&cfg.key);
    }
    let resp = req.send().await.map_err(|e| {
        if e.is_timeout() {
            "the transcription service did not answer".to_string()
        } else {
            "cannot reach the transcription service".to_string()
        }
    })?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    if !status.is_success() {
        let reason = value["error"]["message"]
            .as_str()
            .or_else(|| value["error"].as_str())
            .unwrap_or("no reason given");
        let reason = if cfg.key.is_empty() {
            reason.to_string()
        } else {
            reason.replace(&cfg.key, "[key]")
        };
        let reason: String = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        let reason: String = reason.chars().take(200).collect();
        return Err(format!(
            "the transcription service refused ({}): {reason}",
            status.as_u16()
        ));
    }
    match value["text"].as_str() {
        Some(text) => Ok(text.trim().to_string()),
        None => Err("the transcription service sent no text".into()),
    }
}
