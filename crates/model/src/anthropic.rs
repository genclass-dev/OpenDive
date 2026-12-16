// The Anthropic Messages API provider.
//
// Role: `POST {base}/messages` with `stream: true`, API version 2026-10-21.
// Invariants:
// - Prompt caching: the system prompt carries a cache breakpoint, and so does the last block
//   of the last message. The core keeps the system prompt identical and only appends to the
//   conversation, so every turn reads the previous turn's prefix from the cache.
// - Only `text_delta` pieces are forwarded. Thinking blocks are never forwarded.
// - No sampling parameters are sent (the API version rejects them) unless the configuration
//   turns `quirks.temperature` on for a gateway that wants them.
// - Effort and thinking fields depend on the model (see `tuning`); a field the server rejects
//   with HTTP 400 is dropped once and stays dropped for the life of the provider.
// - A reply the model declined (`stop_reason: "refusal"`) is an error, never an empty success.
// - `ModelStats::input_tokens` is the whole prompt: uncached + cache writes + cache reads.

use async_trait::async_trait;
use base64::Engine;
use opendive_core::model::{ChatRole, ModelProvider, ModelRequest, ModelStats, Part};
use opendive_core::{Error, Result};
use parking_lot::Mutex;
use reqwest::header::{HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::config::{url_host, ProviderConfig, ProviderKind, Resolved, Speed};
use crate::http::{
    error_message, pump, tidy_temperature, Endpoint, Outgoing, StreamEnd, StreamHandler,
};
use crate::sse::SseEvent;

/// The API version this code was written against.
pub const ANTHROPIC_VERSION: &str = "2026-10-21";
/// Beta header for server-side refusal fallbacks (`fallbacks: "default"`).
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// The optional fields currently sent; each can be switched off by a 400 answer.
#[derive(Clone, Debug)]
struct Session {
    effort: Option<&'static str>,
    thinking: Option<Value>,
    fallbacks: bool,
    temperature: bool,
    undo: Option<Box<Session>>,
}

/// Provider for the Anthropic Messages API.
pub struct Anthropic {
    cfg: Resolved,
    ep: Endpoint,
    session: Mutex<Session>,
    /// `anthropic-beta` values from the configuration's headers, to merge with ours.
    user_betas: Option<String>,
}

/// Effort and thinking fields for a model and speed preference.
///
/// Facts (Anthropic model documentation, checked 2026-12-15):
/// - `output_config.effort` exists on Opus 4.5 and later, Sonnet 4.6 and later, Haiku 5.5,
///   Fable and Mythos; Haiku 4.5 and older models reject it.
/// - Thinking is on by default on the 5-generation models. It can be turned off with
///   `{"type":"disabled"}` on Haiku 5.5, Opus 5 and Sonnet 5; Sonnet 5.5 takes
///   `{"type":"between_tools"}` instead; Opus 5.5, Fable and Mythos cannot turn it off.
/// - Opus 4.8 and older run without thinking when the field is omitted.
fn tuning(model: &str, speed: Speed) -> (Option<&'static str>, Option<Value>) {
    let m = model.to_ascii_lowercase();
    let has = |s: &str| m.contains(s);
    let effort_ok = if has("haiku-4")
        || has("sonnet-4-5")
        || has("claude-3")
        || has("opus-4-1")
        || has("opus-4-0")
        || has("sonnet-4-0")
    {
        false
    } else {
        // Current Claude ids, and future ones; anything else is some gateway's own model name.
        has("claude") || has("fable") || has("mythos")
    };
    let effort = match (effort_ok, speed) {
        (false, _) | (true, Speed::Balanced) => None,
        (true, Speed::Fast) => Some("low"),
        (true, Speed::Thorough) => Some("high"),
    };
    let thinking = if speed != Speed::Fast {
        None
    } else if has("haiku-5") {
        Some(json!({ "type": "disabled" }))
    } else if has("sonnet-5-5") {
        Some(json!({ "type": "between_tools" }))
    } else if has("opus-5-5") || has("fable") || has("mythos") {
        None
    } else if has("opus-5") || has("sonnet-5") {
        Some(json!({ "type": "disabled" }))
    } else {
        None
    };
    (effort, thinking)
}

/// Models whose safety classifiers can decline a request and that have a server-side
/// fallback (Anthropic refusals-and-fallback documentation).
fn has_server_fallback(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    [
        "claude-fable-5-2",
        "claude-fable-5-1",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
    ]
    .iter()
    .any(|id| m == *id)
        || m == "claude-opus-5"
}

impl Anthropic {
    /// Build the provider. No network traffic happens here.
    pub fn new(config: &ProviderConfig) -> Result<Self> {
        let cfg = config.resolve()?;
        if cfg.kind != ProviderKind::Anthropic {
            return Err(Error::Model(format!(
                "{}: this configuration is not for the Anthropic Messages API",
                cfg.service.name()
            )));
        }
        if cfg.model.is_empty() {
            return Err(Error::Model(format!(
                "{}: no model. Set OPENDIVE_MODEL",
                cfg.service.name()
            )));
        }
        let ep = Endpoint::new(
            &cfg,
            "messages",
            &[
                ("anthropic-version", ANTHROPIC_VERSION),
                ("accept", "text/event-stream"),
            ],
        )?;
        let user_betas = cfg
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("anthropic-beta"))
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let (effort, thinking) = tuning(&cfg.model, cfg.speed);
        let first_party = {
            let host = url_host(&cfg.base_url);
            host == "api.anthropic.com"
        };
        let session = Session {
            effort,
            thinking,
            fallbacks: first_party && has_server_fallback(&cfg.model),
            temperature: cfg.quirks.temperature,
            undo: None,
        };
        Ok(Self {
            cfg,
            ep,
            session: Mutex::new(session),
            user_betas,
        })
    }

    /// The model id requests are sent to.
    pub fn model(&self) -> &str {
        &self.cfg.model
    }

    /// Whether requests currently ask the API to re-run a declined request on a fallback
    /// model (`fallbacks: "default"`). On by default for the models that support it.
    pub fn uses_refusal_fallback(&self) -> bool {
        self.session.lock().fallbacks && !self.cfg.extra_body.contains_key("fallbacks")
    }

    /// Open (or reuse) the connection with one empty request and report the negotiated
    /// protocol and the time it took. Sends no prompt and needs no valid key.
    pub async fn probe(&self) -> Result<crate::Probe> {
        self.ep.probe().await
    }

    fn messages(&self, req: &ModelRequest) -> Vec<Value> {
        let mut msgs: Vec<Value> = Vec::with_capacity(req.messages.len() + 1);
        for m in &req.messages {
            let role = match m.role {
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
            };
            let mut blocks = Vec::with_capacity(m.parts.len());
            for p in &m.parts {
                match p {
                    Part::Text(t) => {
                        // The API rejects empty text blocks.
                        if !t.is_empty() {
                            blocks.push(json!({ "type": "text", "text": t }));
                        }
                    }
                    Part::Image { mime, data } => {
                        if self.cfg.vision && m.role == ChatRole::User {
                            let b64 =
                                base64::engine::general_purpose::STANDARD.encode(data.as_slice());
                            blocks.push(json!({
                                "type": "image",
                                "source": { "type": "base64", "media_type": mime, "data": b64 }
                            }));
                        }
                    }
                }
            }
            if blocks.is_empty() {
                continue;
            }
            if msgs.is_empty() && m.role == ChatRole::Assistant {
                // The first message must be the user's (history was trimmed mid-exchange).
                msgs.push(json!({ "role": "user", "content": [{ "type": "text", "text": "(earlier turns were trimmed)" }] }));
            }
            msgs.push(json!({ "role": role, "content": blocks }));
        }
        // Breakpoint on the last block of the conversation: this request writes the prefix,
        // the next one (which only appends) reads it.
        if let Some(last) = msgs
            .last_mut()
            .and_then(|m| m.get_mut("content"))
            .and_then(|c| c.as_array_mut())
            .and_then(|blocks| blocks.last_mut())
            .and_then(|b| b.as_object_mut())
        {
            last.insert("cache_control".into(), json!({ "type": "ephemeral" }));
        }
        msgs
    }

    fn body(&self, messages: &[Value], req: &ModelRequest, st: &Session) -> Result<Outgoing> {
        let mut b = Map::new();
        b.insert("model".into(), json!(self.cfg.model));
        b.insert("max_tokens".into(), json!(req.max_tokens.max(1)));
        b.insert("stream".into(), Value::Bool(true));
        if !req.system.is_empty() {
            b.insert(
                "system".into(),
                json!([{ "type": "text", "text": req.system, "cache_control": { "type": "ephemeral" } }]),
            );
        }
        if let Some(effort) = st.effort {
            b.insert("output_config".into(), json!({ "effort": effort }));
        }
        if let Some(thinking) = &st.thinking {
            b.insert("thinking".into(), thinking.clone());
        }
        if st.fallbacks {
            b.insert("fallbacks".into(), json!("default"));
        }
        if st.temperature {
            b.insert(
                "temperature".into(),
                json!(tidy_temperature(req.temperature)),
            );
        }
        for (k, v) in &self.cfg.extra_body {
            if v.is_null() {
                b.remove(k);
            } else {
                b.insert(k.clone(), v.clone());
            }
        }
        b.insert("stream".into(), Value::Bool(true));
        // Messages last: serde_json keeps keys sorted, so order here is only for readers.
        b.insert("messages".into(), Value::Array(messages.to_vec()));

        let wants_beta = b.get("fallbacks").is_some_and(|f| f == "default") && st.fallbacks;
        let header = if wants_beta {
            let value = match &self.user_betas {
                Some(u) if u.split(',').any(|x| x.trim() == FALLBACK_BETA) => u.clone(),
                Some(u) => format!("{u},{FALLBACK_BETA}"),
                None => FALLBACK_BETA.to_string(),
            };
            let v = HeaderValue::from_str(&value).map_err(|_| {
                Error::Model("invalid anthropic-beta header in the configuration".to_string())
            })?;
            Some((HeaderName::from_static("anthropic-beta"), v))
        } else {
            None
        };
        let bytes = serde_json::to_vec(&Value::Object(b))
            .map_err(|e| Error::Model(format!("could not encode the request: {e}")))?;
        Ok((bytes, header))
    }

    /// The API answered 400 with `text`. Drop the optional field it names, if any.
    fn adjust(&self, text: &str) -> bool {
        let t = text.to_lowercase();
        let mut st = self.session.lock();
        if let Some(prev) = st.undo.take() {
            *st = *prev;
            return false;
        }
        let user_set = |k: &str| self.cfg.extra_body.contains_key(k);
        if st.temperature && t.contains("temperature") && !user_set("temperature") {
            st.temperature = false;
            return true;
        }
        if st.fallbacks
            && (t.contains("fallback") || t.contains("anthropic-beta"))
            && !user_set("fallbacks")
        {
            st.fallbacks = false;
            return true;
        }
        if st.thinking.is_some() && t.contains("thinking") && !user_set("thinking") {
            st.thinking = None;
            return true;
        }
        if st.effort.is_some()
            && (t.contains("effort") || t.contains("output_config"))
            && !user_set("output_config")
        {
            st.effort = None;
            return true;
        }
        // A gateway that rejects unknown fields without naming them: one attempt with none
        // of the optional fields, undone if it does not help.
        let field_complaint = [
            "extra inputs",
            "not permitted",
            "unknown field",
            "unexpected",
            "unrecognized",
            "additional propert",
            "not supported",
            "unsupported",
        ]
        .iter()
        .any(|m| t.contains(m));
        if field_complaint && (st.effort.is_some() || st.thinking.is_some() || st.fallbacks) {
            let before = Box::new(st.clone());
            st.effort = None;
            st.thinking = None;
            st.fallbacks = false;
            st.undo = Some(before);
            return true;
        }
        false
    }
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    delta: Option<Delta>,
    #[serde(default)]
    message: Option<MessageStart>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Delta {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    stop_details: Option<Value>,
}

#[derive(Deserialize)]
struct MessageStart {
    #[serde(default)]
    usage: Option<Value>,
}

struct Handler {
    out: UnboundedSender<String>,
    input: u32,
    cache_read: u32,
    cache_write: u32,
    output: u32,
    done: bool,
    closed: bool,
    stop_reason: Option<String>,
    stop_category: Option<String>,
    error: Option<String>,
    sent_bytes: usize,
}

impl Handler {
    fn new(out: UnboundedSender<String>) -> Self {
        Self {
            out,
            input: 0,
            cache_read: 0,
            cache_write: 0,
            output: 0,
            done: false,
            closed: false,
            stop_reason: None,
            stop_category: None,
            error: None,
            sent_bytes: 0,
        }
    }

    fn stats(&self) -> ModelStats {
        ModelStats {
            input_tokens: self
                .input
                .saturating_add(self.cache_read)
                .saturating_add(self.cache_write),
            cached_input_tokens: self.cache_read,
            output_tokens: self.output,
        }
    }

    fn usage(&mut self, u: &Value) {
        let n = |k: &str| {
            u.get(k)
                .and_then(|v| v.as_u64())
                .map(|v| v.min(u32::MAX as u64) as u32)
        };
        if let Some(v) = n("input_tokens") {
            self.input = v;
        }
        if let Some(v) = n("cache_read_input_tokens") {
            self.cache_read = v;
        }
        if let Some(v) = n("cache_creation_input_tokens") {
            self.cache_write = v;
        }
        if let Some(v) = n("output_tokens") {
            self.output = v;
        }
    }

    fn apply(&mut self, ev: Event) {
        match ev.kind.as_str() {
            "content_block_delta" => {
                if let Some(d) = ev.delta {
                    if d.kind.as_deref() == Some("text_delta") {
                        if let Some(t) = d.text.filter(|t| !t.is_empty()) {
                            self.sent_bytes += t.len();
                            if self.out.send(t).is_err() {
                                self.closed = true;
                            }
                        }
                    }
                }
            }
            "message_start" => {
                if let Some(u) = ev.message.and_then(|m| m.usage) {
                    self.usage(&u);
                }
            }
            "message_delta" => {
                if let Some(u) = ev.usage {
                    self.usage(&u);
                }
                if let Some(d) = ev.delta {
                    if let Some(r) = d.stop_reason {
                        self.stop_reason = Some(r);
                    }
                    if let Some(cat) = d
                        .stop_details
                        .as_ref()
                        .and_then(|s| s.get("category"))
                        .and_then(|c| c.as_str())
                    {
                        self.stop_category = Some(cat.to_string());
                    }
                }
            }
            "message_stop" => self.done = true,
            "error" => {
                let wrapped = json!({ "error": ev.error.unwrap_or(Value::Null) });
                let msg = error_message(wrapped.to_string().as_bytes());
                self.error = Some(if msg.is_empty() {
                    "the API reported an error in the stream".to_string()
                } else {
                    msg
                });
                self.done = true;
            }
            // ping, content_block_start, content_block_stop, and event types added later.
            _ => {}
        }
    }
}

impl StreamHandler for Handler {
    fn on_data(&mut self, ev: SseEvent<'_>) -> bool {
        let data = ev.data.trim_ascii();
        if data.is_empty() || self.done {
            return true;
        }
        match serde_json::from_slice::<Event>(data) {
            Ok(e) => {
                self.apply(e);
                true
            }
            Err(_) => ev.boundary,
        }
    }

    fn finished(&self) -> bool {
        self.done || self.closed
    }

    fn abandoned(&self) -> bool {
        self.closed
    }
}

#[async_trait]
impl ModelProvider for Anthropic {
    fn id(&self) -> String {
        format!("{}:{}", self.ep.label, self.cfg.model)
    }

    fn supports_vision(&self) -> bool {
        self.cfg.vision
    }

    async fn stream(
        &self,
        req: ModelRequest,
        out: UnboundedSender<String>,
        cancel: CancellationToken,
    ) -> Result<ModelStats> {
        if cancel.is_cancelled() {
            return Ok(ModelStats::default());
        }
        {
            let mut st = self.session.lock();
            if let Some(prev) = st.undo.take() {
                *st = *prev;
            }
        }
        let messages = self.messages(&req);
        let label = self.ep.label.as_str();
        if messages.is_empty() {
            return Err(Error::Model(format!(
                "{label}: the request has no message with content"
            )));
        }
        let opened = self
            .ep
            .open(
                &cancel,
                || {
                    let st = self.session.lock().clone();
                    self.body(&messages, &req, &st)
                },
                |_code, text| self.adjust(text),
            )
            .await?;
        let Some(resp) = opened else {
            return Ok(ModelStats::default());
        };
        self.session.lock().undo = None;

        let mut h = Handler::new(out);
        let end = pump(resp, &cancel, label, &mut h).await;
        if matches!(end, Ok(StreamEnd::Cancelled)) {
            return Ok(h.stats());
        }
        if let Some(e) = h.error {
            return Err(Error::Model(format!("{label}: {e}")));
        }
        let end = end?;
        if h.stop_reason.as_deref() == Some("refusal") {
            let category = h.stop_category.as_deref().unwrap_or("no category given");
            return Err(Error::Model(format!(
                "{label}: the model declined this request (refusal: {category})"
            )));
        }
        if end == StreamEnd::Eof && !h.closed {
            return Err(Error::Model(format!(
                "{label} closed the stream before the reply was complete"
            )));
        }
        Ok(h.stats())
    }

    async fn warm(&self) {
        self.ep.warm().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Service;
    use opendive_core::model::Message;
    use std::sync::Arc;

    fn provider(cfg: ProviderConfig) -> Anthropic {
        Anthropic::new(&cfg).unwrap()
    }

    fn request() -> ModelRequest {
        ModelRequest {
            system: "rules".into(),
            messages: vec![
                Message::user("screen 1"),
                Message::assistant("click 3"),
                Message {
                    role: ChatRole::User,
                    parts: vec![
                        Part::Text("screen 2".into()),
                        Part::Text(String::new()),
                        Part::Image {
                            mime: "image/jpeg",
                            data: Arc::new(vec![255, 216, 255]),
                        },
                    ],
                },
            ],
            max_tokens: 512,
            temperature: 0.3,
        }
    }

    fn body_of(p: &Anthropic, req: &ModelRequest) -> (Value, Option<String>) {
        let st = p.session.lock().clone();
        let (bytes, header) = p.body(&p.messages(req), req, &st).unwrap();
        (
            serde_json::from_slice(&bytes).unwrap(),
            header.map(|(_, v)| v.to_str().unwrap().to_string()),
        )
    }

    #[test]
    fn default_body_marks_the_cache_prefix_and_turns_thinking_down() {
        let p = provider(ProviderConfig::preset(Service::Anthropic).with_api_key("k"));
        assert_eq!(p.id(), "anthropic:claude-haiku-5-5");
        let (b, beta) = body_of(&p, &request());
        assert_eq!(b["model"], "claude-haiku-5-5");
        assert_eq!(b["max_tokens"], 512);
        assert_eq!(b["stream"], true);
        assert_eq!(
            b["system"],
            json!([{ "type": "text", "text": "rules", "cache_control": { "type": "ephemeral" } }])
        );
        assert_eq!(b["output_config"], json!({ "effort": "low" }));
        assert_eq!(b["thinking"], json!({ "type": "disabled" }));
        assert!(b.get("temperature").is_none());
        assert!(b.get("fallbacks").is_none());
        assert!(beta.is_none());
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(
            msgs[0],
            json!({ "role": "user", "content": [{ "type": "text", "text": "screen 1" }] })
        );
        // Vision is on for the preset: text, then the image, which is the last block and so
        // carries the breakpoint. The empty text part is gone.
        let last = msgs[2]["content"].as_array().unwrap();
        assert_eq!(last.len(), 2);
        assert_eq!(last[1]["type"], "image");
        assert_eq!(
            last[1]["source"],
            json!({ "type": "base64", "media_type": "image/jpeg", "data": "/9j/" })
        );
        assert_eq!(last[1]["cache_control"], json!({ "type": "ephemeral" }));
        assert!(last[0].get("cache_control").is_none());
    }

    #[test]
    fn tuning_per_model() {
        let t = |m: &str, s: Speed| tuning(m, s);
        assert_eq!(
            t("claude-haiku-5-5", Speed::Fast),
            (Some("low"), Some(json!({"type":"disabled"})))
        );
        assert_eq!(
            t("claude-sonnet-5-5", Speed::Fast),
            (Some("low"), Some(json!({"type":"between_tools"})))
        );
        assert_eq!(t("claude-opus-5-5", Speed::Fast), (Some("low"), None));
        assert_eq!(t("claude-fable-5-2", Speed::Fast), (Some("low"), None));
        assert_eq!(
            t("claude-opus-5", Speed::Fast),
            (Some("low"), Some(json!({"type":"disabled"})))
        );
        assert_eq!(t("claude-opus-4-8", Speed::Fast), (Some("low"), None));
        assert_eq!(t("claude-haiku-4-5", Speed::Fast), (None, None));
        assert_eq!(t("some-gateway-model", Speed::Fast), (None, None));
        assert_eq!(t("claude-haiku-5-5", Speed::Balanced), (None, None));
        assert_eq!(t("claude-opus-5-5", Speed::Thorough), (Some("high"), None));
    }

    #[test]
    fn fallbacks_only_for_models_that_have_them_on_the_first_party_api() {
        let p = provider(
            ProviderConfig::preset(Service::Anthropic)
                .with_api_key("k")
                .with_model("claude-opus-5-5"),
        );
        assert!(p.uses_refusal_fallback());
        let (b, beta) = body_of(&p, &request());
        assert_eq!(b["fallbacks"], "default");
        assert_eq!(beta.as_deref(), Some(FALLBACK_BETA));
        assert!(b.get("thinking").is_none());

        // The user's own beta values are kept.
        let p = provider(
            ProviderConfig::preset(Service::Anthropic)
                .with_api_key("k")
                .with_model("claude-opus-5-5")
                .with_header("Anthropic-Beta", "something-2026-01-01"),
        );
        assert_eq!(
            body_of(&p, &request()).1.unwrap(),
            format!("something-2026-01-01,{FALLBACK_BETA}")
        );

        // Opt out with a null in extra_body; no beta header then.
        let p = provider(
            ProviderConfig::preset(Service::Anthropic)
                .with_api_key("k")
                .with_model("claude-opus-5-5")
                .with_body_field("fallbacks", Value::Null),
        );
        let (b, beta) = body_of(&p, &request());
        assert!(b.get("fallbacks").is_none());
        assert!(beta.is_none());
        assert!(!p.uses_refusal_fallback());

        // Not on a gateway.
        let p = provider(
            ProviderConfig::preset(Service::Anthropic)
                .with_api_key("k")
                .with_model("claude-opus-5-5")
                .with_base_url("https://gateway.example.com/v1"),
        );
        assert!(!p.uses_refusal_fallback());
    }

    #[test]
    fn vision_off_drops_images_and_first_turn_is_always_the_users() {
        let p = provider(
            ProviderConfig::preset(Service::Anthropic)
                .with_api_key("k")
                .with_vision(false),
        );
        let mut req = request();
        req.messages.remove(0);
        let (b, _) = body_of(&p, &req);
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(
            msgs[1],
            json!({ "role": "assistant", "content": [{ "type": "text", "text": "click 3" }] })
        );
        assert_eq!(
            msgs[2]["content"],
            json!([{ "type": "text", "text": "screen 2", "cache_control": { "type": "ephemeral" } }])
        );
    }

    #[test]
    fn adjust_drops_the_named_field() {
        let p = provider(ProviderConfig::preset(Service::Anthropic).with_api_key("k"));
        assert!(p.adjust(r#"{"type":"error","error":{"type":"invalid_request_error","message":"thinking: type \"disabled\" is not supported for this model"}}"#));
        assert!(p.session.lock().thinking.is_none());
        assert!(p.session.lock().effort.is_some());
        assert!(p.adjust("output_config.effort: Extra inputs are not permitted"));
        assert!(p.session.lock().effort.is_none());
        assert!(!p.adjust("prompt is too long: 1200000 tokens > 1000000 maximum"));

        let mut cfg = ProviderConfig::preset(Service::Anthropic).with_api_key("k");
        cfg.quirks.temperature = Some(true);
        let p = provider(cfg);
        assert_eq!(body_of(&p, &request()).0["temperature"], 0.3);
        assert!(p.adjust("temperature: Extra inputs are not permitted"));
        assert!(body_of(&p, &request()).0.get("temperature").is_none());
    }
}
