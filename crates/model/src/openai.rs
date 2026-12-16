// The OpenAI-style chat completions provider.
//
// Role: one implementation for every service that speaks `POST {base}/chat/completions` with
// `stream: true`: OpenAI, OpenRouter, Groq, Cerebras, Together, Fireworks, DeepSeek, Mistral,
// xAI, Gemini's compatible endpoint, Azure OpenAI and local servers.
// Invariants:
// - Text is forwarded the moment the SSE line that carries it is complete. Reasoning text
//   (`reasoning`, `reasoning_content`, a leading `<think>` block) is never forwarded.
// - Optional request fields (the output-limit field name, temperature, stream_options, the
//   low-effort fields) are corrected at most once each when a server answers 400 or 422, and
//   the correction is remembered for the life of the provider.
// - Fields from `extra_body` are the user's: they replace built-in fields and are never
//   dropped. A JSON null there removes the built-in field of that name.
// - Images are sent only when vision is on, as data-URL image parts on user messages.
// - `ModelStats::input_tokens` is the whole prompt including cached tokens.

use async_trait::async_trait;
use base64::Engine;
use opendive_core::model::{ChatRole, ModelProvider, ModelRequest, ModelStats, Part};
use opendive_core::{Error, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::config::{
    MaxTokensField, ProviderConfig, ProviderKind, Quirks, Resolved, Service, Speed,
};
use crate::http::{
    error_message, is_json_body, pump, read_body, tidy_temperature, Endpoint, StreamEnd,
    StreamHandler,
};
use crate::sse::SseEvent;

/// What this provider currently sends; starts from the service's quirks and changes when a
/// server rejects a field.
#[derive(Clone, Debug)]
struct Session {
    max_tokens_field: MaxTokensField,
    tokens_field_switched: bool,
    temperature: bool,
    stream_usage: bool,
    /// Ask OpenAI not to pad stream events (`include_obfuscation: false`): fewer bytes.
    lean_stream: bool,
    fast_body: Map<String, Value>,
    /// The state before an attempt that dropped every optional field at once. Restored when
    /// that attempt fails too, forgotten when it works.
    undo: Option<Box<Session>>,
}

/// Provider for OpenAI-compatible chat completions endpoints.
pub struct OpenAiCompat {
    cfg: Resolved,
    ep: Endpoint,
    session: Mutex<Session>,
    discovered: OnceCell<String>,
}

impl OpenAiCompat {
    /// Build the provider. No network traffic happens here.
    pub fn new(config: &ProviderConfig) -> Result<Self> {
        let cfg = config.resolve()?;
        if cfg.kind != ProviderKind::OpenAiCompat {
            return Err(Error::Model(format!(
                "{}: this configuration is not for an OpenAI-compatible endpoint",
                cfg.service.name()
            )));
        }
        let ep = Endpoint::new(&cfg, "chat/completions", &[("accept", "text/event-stream")])?;
        let q = &cfg.quirks;
        let session = Session {
            max_tokens_field: q.max_tokens_field,
            tokens_field_switched: false,
            temperature: q.temperature,
            stream_usage: q.stream_usage,
            lean_stream: matches!(cfg.service, Service::OpenAi | Service::Azure),
            fast_body: q.fast_body.clone(),
            undo: None,
        };
        Ok(Self {
            cfg,
            ep,
            session: Mutex::new(session),
            discovered: OnceCell::new(),
        })
    }

    /// The model id in use: the configured one, or the one the server reported. `None` until
    /// a server without a configured model has been asked.
    pub fn model(&self) -> Option<String> {
        if !self.cfg.model.is_empty() {
            Some(self.cfg.model.clone())
        } else {
            self.discovered.get().cloned()
        }
    }

    /// The request quirks as they stand now, after any corrections made during this session.
    pub fn quirks(&self) -> Quirks {
        let st = self.session.lock();
        Quirks {
            max_tokens_field: st.max_tokens_field,
            temperature: st.temperature,
            stream_usage: st.stream_usage,
            fast_body: st.fast_body.clone(),
            ..self.cfg.quirks.clone()
        }
    }

    /// Open (or reuse) the connection with one empty request and report the negotiated
    /// protocol and the time it took. Sends no prompt and needs no valid key.
    pub async fn probe(&self) -> Result<crate::Probe> {
        self.ep.probe().await
    }

    async fn resolve_model(&self) -> Result<String> {
        if !self.cfg.model.is_empty() {
            return Ok(self.cfg.model.clone());
        }
        let label = &self.ep.label;
        self.discovered
            .get_or_try_init(|| async {
                let listing = self.ep.get_json("models").await.map_err(|e| {
                    let inner = match e {
                        Error::Model(m) | Error::Timeout(m) => m,
                        other => other.to_string(),
                    };
                    Error::Model(format!(
                        "{label}: no model is configured and the server could not be asked for one ({inner}). Set OPENDIVE_MODEL."
                    ))
                })?;
                pick_model(&listing).ok_or_else(|| {
                    Error::Model(format!(
                        "{label}: the server lists no models. Load or pull one first, or set OPENDIVE_MODEL."
                    ))
                })
            })
            .await
            .cloned()
    }

    fn messages(&self, req: &ModelRequest) -> Value {
        let mut msgs = Vec::with_capacity(req.messages.len() + 1);
        if !req.system.is_empty() {
            msgs.push(json!({ "role": "system", "content": req.system }));
        }
        for m in &req.messages {
            let role = match m.role {
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
            };
            let with_images = self.cfg.vision
                && m.role == ChatRole::User
                && m.parts.iter().any(|p| matches!(p, Part::Image { .. }));
            if !with_images {
                msgs.push(json!({ "role": role, "content": m.text() }));
                continue;
            }
            let mut parts = Vec::with_capacity(m.parts.len());
            for p in &m.parts {
                match p {
                    Part::Text(t) => {
                        if !t.is_empty() {
                            parts.push(json!({ "type": "text", "text": t }));
                        }
                    }
                    Part::Image { mime, data } => {
                        let mut url = String::with_capacity(data.len() / 3 * 4 + 40);
                        url.push_str("data:");
                        url.push_str(mime);
                        url.push_str(";base64,");
                        base64::engine::general_purpose::STANDARD
                            .encode_string(data.as_slice(), &mut url);
                        parts.push(json!({ "type": "image_url", "image_url": { "url": url } }));
                    }
                }
            }
            msgs.push(json!({ "role": role, "content": parts }));
        }
        Value::Array(msgs)
    }

    fn body(
        &self,
        model: &str,
        messages: &Value,
        req: &ModelRequest,
        st: &Session,
    ) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Body<'a> {
            model: &'a str,
            messages: &'a Value,
            stream: bool,
            #[serde(flatten)]
            rest: Map<String, Value>,
        }
        let mut rest = Map::new();
        if st.stream_usage || st.lean_stream {
            let mut so = Map::new();
            if st.stream_usage {
                so.insert("include_usage".into(), Value::Bool(true));
            }
            if st.lean_stream {
                so.insert("include_obfuscation".into(), Value::Bool(false));
            }
            rest.insert("stream_options".into(), Value::Object(so));
        }
        if req.max_tokens > 0 {
            rest.insert(st.max_tokens_field.key().into(), json!(req.max_tokens));
        }
        if st.temperature {
            rest.insert(
                "temperature".into(),
                json!(tidy_temperature(req.temperature)),
            );
        }
        match self.cfg.speed {
            Speed::Fast => {
                for (k, v) in &st.fast_body {
                    rest.insert(k.clone(), v.clone());
                }
            }
            Speed::Balanced => {}
            Speed::Thorough => {
                // Only where the service is known to have an effort setting.
                if st.fast_body.contains_key("reasoning_effort") {
                    rest.insert("reasoning_effort".into(), json!("high"));
                } else if st.fast_body.contains_key("reasoning") {
                    rest.insert("reasoning".into(), json!({ "effort": "high" }));
                }
            }
        }
        for (k, v) in &self.cfg.extra_body {
            if v.is_null() {
                rest.remove(k);
            } else {
                rest.insert(k.clone(), v.clone());
            }
        }
        // The three fixed fields win over anything of the same name in `rest`.
        for fixed in ["model", "messages", "stream"] {
            rest.remove(fixed);
        }
        serde_json::to_vec(&Body {
            model,
            messages,
            stream: true,
            rest,
        })
        .map_err(|e| Error::Model(format!("could not encode the request: {e}")))
    }

    /// The server answered 400 or 422 with `text`. Change what is sent if the answer points
    /// at an optional field; return whether another attempt is worth making.
    fn adjust(&self, text: &str) -> bool {
        let t = text.to_lowercase();
        let mut st = self.session.lock();

        // The previous attempt was the "drop everything optional" one and it failed as well:
        // the problem is elsewhere. Put the fields back and report the error.
        if let Some(prev) = st.undo.take() {
            *st = *prev;
            return false;
        }
        if !is_field_complaint(&t) {
            return false;
        }
        let user_set = |k: &str| self.cfg.extra_body.contains_key(k);
        // A complaint about a field the user put in `extra_body` cannot be fixed here.
        let names_user_field = self
            .cfg
            .extra_body
            .keys()
            .filter(|k| !matches!(k.as_str(), "model" | "messages" | "stream"))
            .any(|k| t.contains(&k.to_lowercase()));
        if names_user_field {
            return false;
        }

        // 1. A low-effort field the service preset added.
        if self.cfg.speed == Speed::Fast {
            let mut keys: Vec<String> = st.fast_body.keys().cloned().collect();
            keys.sort_by_key(|k| std::cmp::Reverse(k.len()));
            for key in keys {
                if user_set(&key) || !names_field(&t, &key, st.fast_body.get(&key)) {
                    continue;
                }
                step_down_or_remove(&mut st.fast_body, &key);
                return true;
            }
        }
        // 2. stream_options.
        if (st.stream_usage || st.lean_stream) && !user_set("stream_options") {
            if st.lean_stream && t.contains("include_obfuscation") {
                st.lean_stream = false;
                return true;
            }
            if t.contains("stream_options") || t.contains("include_usage") {
                st.stream_usage = false;
                st.lean_stream = false;
                return true;
            }
        }
        // 3. temperature.
        if st.temperature && t.contains("temperature") && !user_set("temperature") {
            st.temperature = false;
            return true;
        }
        // 4. The name of the output-limit field.
        let sent = st.max_tokens_field;
        if !st.tokens_field_switched && t.contains(sent.key()) && !user_set(sent.key()) {
            st.max_tokens_field = sent.other();
            st.tokens_field_switched = true;
            return true;
        }
        // 5. The server complains about a field but does not say which one we recognise:
        //    try once without every optional field, and undo that if it does not help.
        let names_known_field = ["max_tokens", "max_completion_tokens", "temperature"]
            .iter()
            .any(|k| t.contains(k));
        let has_optional = st.stream_usage
            || st.lean_stream
            || (self.cfg.speed == Speed::Fast && !st.fast_body.is_empty());
        if has_optional && !names_known_field {
            let before = Box::new(st.clone());
            st.stream_usage = false;
            st.lean_stream = false;
            st.fast_body.clear();
            st.undo = Some(before);
            return true;
        }
        false
    }
}

/// Whether an error text reads like "this request field is not accepted", as opposed to a
/// problem with the content (too long, bad image, unknown model).
fn is_field_complaint(lower: &str) -> bool {
    const MARKERS: &[&str] = &[
        "unsupported",
        "not supported",
        "does not support",
        "doesn't support",
        "unrecognized",
        "unrecognised",
        "unknown",
        "unexpected",
        "extra inputs",
        "extra fields",
        "extra_forbidden",
        "not permitted",
        "not allowed",
        "additional propert",
        "invalid parameter",
        "invalid_parameter",
        "invalid value",
        "invalid_value",
        "only the default",
        "not a valid",
        "is not valid",
        "is invalid",
        "deprecated",
        "instead",
        "must be one of",
        "should be one of",
        "expected one of",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

/// Whether an error text names this body field (or, for object values, one of its keys).
fn names_field(lower: &str, key: &str, value: Option<&Value>) -> bool {
    if lower.contains(&key.to_lowercase()) {
        return true;
    }
    match value {
        Some(Value::Object(o)) => o
            .keys()
            .any(|k| k.len() > 5 && lower.contains(&k.to_lowercase())),
        _ => false,
    }
}

/// Lower an effort setting one step (none -> minimal -> low), or remove the field when there
/// is no lower step or it is not an effort setting.
fn step_down_or_remove(fast: &mut Map<String, Value>, key: &str) {
    fn next(effort: &str) -> Option<&'static str> {
        match effort {
            "none" => Some("minimal"),
            "minimal" => Some("low"),
            _ => None,
        }
    }
    let stepped = match fast.get_mut(key) {
        Some(Value::String(e)) if key == "reasoning_effort" => match next(e) {
            Some(n) => {
                *e = n.to_string();
                true
            }
            None => false,
        },
        Some(Value::Object(o)) if key == "reasoning" => {
            match o.get("effort").and_then(|e| e.as_str()).and_then(next) {
                Some(n) => {
                    o.insert("effort".into(), json!(n));
                    true
                }
                None => false,
            }
        }
        _ => false,
    };
    if !stepped {
        fast.remove(key);
    }
}

/// The first usable model id in a `/models` listing.
fn pick_model(listing: &Value) -> Option<String> {
    let items = listing
        .get("data")
        .or_else(|| listing.get("models"))
        .and_then(|d| d.as_array())
        .or_else(|| listing.as_array())?;
    let id_of = |item: &Value| -> Option<String> {
        match item {
            Value::String(s) => Some(s.clone()),
            Value::Object(o) => ["id", "name", "model"]
                .iter()
                .find_map(|k| o.get(*k).and_then(|v| v.as_str()))
                .map(str::to_string),
            _ => None,
        }
    };
    let ids: Vec<String> = items
        .iter()
        .filter_map(id_of)
        .filter(|s| !s.is_empty())
        .collect();
    ids.iter()
        .find(|id| {
            let l = id.to_lowercase();
            !(l.contains("embed")
                || l.contains("rerank")
                || l.contains("whisper")
                || l.contains("tts"))
        })
        .or_else(|| ids.first())
        .cloned()
}

fn num(v: &Value, key: &str) -> Option<u32> {
    let n = v.get(key)?;
    let f = n.as_u64().map(|u| u as f64).or_else(|| n.as_f64())?;
    if f < 0.0 {
        None
    } else {
        Some(f.min(u32::MAX as f64) as u32)
    }
}

/// Token counts from a usage object, whichever naming the server uses.
fn stats_from_usage(u: &Value) -> ModelStats {
    let input = num(u, "prompt_tokens")
        .or_else(|| num(u, "input_tokens"))
        .unwrap_or(0);
    let output = num(u, "completion_tokens")
        .or_else(|| num(u, "output_tokens"))
        .unwrap_or(0);
    let cached = u
        .get("prompt_tokens_details")
        .and_then(|d| num(d, "cached_tokens"))
        .or_else(|| {
            u.get("input_tokens_details")
                .and_then(|d| num(d, "cached_tokens"))
        })
        .or_else(|| num(u, "prompt_cache_hit_tokens"))
        .or_else(|| num(u, "cache_read_input_tokens"))
        .or_else(|| num(u, "cached_tokens"))
        .unwrap_or(0);
    ModelStats {
        input_tokens: input,
        cached_input_tokens: cached.min(input.max(cached)),
        output_tokens: output,
    }
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    x_groq: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Option<Delta>,
    /// Present instead of `delta` when a server ignores `stream: true`.
    #[serde(default)]
    message: Option<Delta>,
    #[serde(default)]
    finish_reason: Option<String>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Delta {
    #[serde(default)]
    content: Option<Content>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    /// Some services send a list of typed parts; only text parts are the reply.
    Parts(Vec<ContentPart>),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
struct ContentPart {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

/// Removes a leading `<think>...</think>` block from a text stream without delaying text
/// that does not start with one.
struct ThinkFilter {
    state: ThinkState,
    buf: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThinkState {
    Start,
    Inside,
    AfterClose,
    Pass,
}

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";

impl ThinkFilter {
    fn new() -> Self {
        Self {
            state: ThinkState::Start,
            buf: String::new(),
        }
    }

    fn push(&mut self, text: String, emit: &mut dyn FnMut(String)) {
        if self.state == ThinkState::Pass {
            emit(text);
            return;
        }
        self.buf.push_str(&text);
        loop {
            match self.state {
                ThinkState::Start => {
                    let t = self.buf.trim_start();
                    if t.is_empty() || (t.len() < THINK_OPEN.len() && THINK_OPEN.starts_with(t)) {
                        return;
                    }
                    if let Some(rest) = t.strip_prefix(THINK_OPEN) {
                        self.buf = rest.to_string();
                        self.state = ThinkState::Inside;
                    } else {
                        self.state = ThinkState::Pass;
                        emit(std::mem::take(&mut self.buf));
                        return;
                    }
                }
                ThinkState::Inside => {
                    if let Some(i) = self.buf.find(THINK_CLOSE) {
                        self.buf = self.buf[i + THINK_CLOSE.len()..].to_string();
                        self.state = ThinkState::AfterClose;
                    } else {
                        // Keep only what could be the start of the closing tag.
                        let mut keep = self.buf.len().saturating_sub(THINK_CLOSE.len() - 1);
                        while !self.buf.is_char_boundary(keep) {
                            keep += 1;
                        }
                        self.buf.drain(..keep);
                        return;
                    }
                }
                ThinkState::AfterClose => {
                    let t = self.buf.trim_start();
                    if t.is_empty() {
                        self.buf.clear();
                        return;
                    }
                    let rest = t.to_string();
                    self.buf.clear();
                    self.state = ThinkState::Pass;
                    emit(rest);
                    return;
                }
                ThinkState::Pass => return,
            }
        }
    }

    /// The stream ended. Text held back while deciding is real text; an unclosed block is not.
    fn finish(&mut self, emit: &mut dyn FnMut(String)) {
        if self.state == ThinkState::Start && !self.buf.is_empty() {
            emit(std::mem::take(&mut self.buf));
        }
        self.buf.clear();
        self.state = ThinkState::Pass;
    }
}

struct Handler {
    out: UnboundedSender<String>,
    filter: Option<ThinkFilter>,
    stats: ModelStats,
    done: bool,
    closed: bool,
    saw_finish: bool,
    finish_reason: Option<String>,
    error: Option<String>,
    sent_bytes: usize,
}

impl Handler {
    fn new(out: UnboundedSender<String>, strip_think: bool) -> Self {
        Self {
            out,
            filter: strip_think.then(ThinkFilter::new),
            stats: ModelStats::default(),
            done: false,
            closed: false,
            saw_finish: false,
            finish_reason: None,
            error: None,
            sent_bytes: 0,
        }
    }

    fn text(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        let out = &self.out;
        let mut sent = 0usize;
        let mut closed = false;
        let mut emit = |piece: String| {
            if piece.is_empty() {
                return;
            }
            sent += piece.len();
            if out.send(piece).is_err() {
                closed = true;
            }
        };
        match &mut self.filter {
            Some(f) => f.push(text, &mut emit),
            None => emit(text),
        }
        self.sent_bytes += sent;
        self.closed |= closed;
    }

    fn flush(&mut self) {
        if let Some(mut f) = self.filter.take() {
            let out = &self.out;
            let mut sent = 0usize;
            f.finish(&mut |piece: String| {
                sent += piece.len();
                let _ = out.send(piece);
            });
            self.sent_bytes += sent;
        }
    }

    fn apply(&mut self, chunk: Chunk) {
        if let Some(err) = chunk.error.filter(|e| !e.is_null()) {
            self.fail(&err);
            return;
        }
        for choice in chunk.choices {
            if let Some(err) = choice.error.filter(|e| !e.is_null()) {
                self.fail(&err);
                return;
            }
            let content = choice
                .delta
                .and_then(|d| d.content)
                .or(choice.message.and_then(|m| m.content));
            match content {
                Some(Content::Text(t)) => self.text(t),
                Some(Content::Parts(parts)) => {
                    for p in parts {
                        let is_text = p
                            .kind
                            .as_deref()
                            .is_none_or(|k| k == "text" || k == "output_text");
                        if let (true, Some(t)) = (is_text, p.text) {
                            self.text(t);
                        }
                    }
                }
                Some(Content::Other(_)) | None => {}
            }
            if let Some(reason) = choice.finish_reason {
                self.saw_finish = true;
                self.finish_reason = Some(reason);
            }
        }
        let usage = chunk.usage.filter(|u| u.is_object()).or_else(|| {
            chunk
                .x_groq
                .and_then(|x| x.get("usage").cloned())
                .filter(|u| u.is_object())
        });
        if let Some(u) = usage {
            self.stats = stats_from_usage(&u);
        }
    }

    fn fail(&mut self, err: &Value) {
        let wrapped = json!({ "error": err });
        let msg = error_message(wrapped.to_string().as_bytes());
        self.error = Some(if msg.is_empty() {
            "the server reported an error in the stream".to_string()
        } else {
            msg
        });
        self.done = true;
    }
}

impl StreamHandler for Handler {
    fn on_data(&mut self, ev: SseEvent<'_>) -> bool {
        let data = ev.data.trim_ascii();
        if data.is_empty() || self.done {
            return true;
        }
        if data == b"[DONE]" {
            self.done = true;
            return true;
        }
        match serde_json::from_slice::<Chunk>(data) {
            Ok(chunk) => {
                self.apply(chunk);
                true
            }
            // Not JSON yet: either more `data:` lines follow, or (at the boundary) it is
            // something this client does not know and can skip.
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
impl ModelProvider for OpenAiCompat {
    fn id(&self) -> String {
        format!(
            "{}:{}",
            self.ep.label,
            self.model().unwrap_or_else(|| "auto".to_string())
        )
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
            // An earlier request may have ended between a trial and its verdict.
            let mut st = self.session.lock();
            if let Some(prev) = st.undo.take() {
                *st = *prev;
            }
        }
        let model = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(ModelStats::default()),
            m = self.resolve_model() => m?,
        };
        let messages = self.messages(&req);
        let opened = self
            .ep
            .open(
                &cancel,
                || {
                    let st = self.session.lock().clone();
                    Ok((self.body(&model, &messages, &req, &st)?, None))
                },
                |_code, text| self.adjust(text),
            )
            .await;
        let resp = match opened {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(ModelStats::default()),
            Err(e) => return Err(e),
        };
        // The request was accepted: a trial without optional fields becomes the rule.
        self.session.lock().undo = None;

        let label = self.ep.label.as_str();
        let mut h = Handler::new(out, self.cfg.quirks.strip_think);
        if is_json_body(&resp) {
            // The server ignored `stream: true` and sent the whole reply as one document.
            let Some(bytes) = read_body(resp, &cancel, label).await? else {
                return Ok(h.stats);
            };
            match serde_json::from_slice::<Chunk>(&bytes) {
                Ok(chunk) => h.apply(chunk),
                Err(e) => {
                    return Err(Error::Model(format!(
                        "{label} sent an answer that could not be read: {e}"
                    )));
                }
            }
            h.flush();
            return match h.error {
                Some(e) => Err(Error::Model(format!("{label}: {e}"))),
                None => Ok(h.stats),
            };
        }

        let end = pump(resp, &cancel, label, &mut h).await;
        if matches!(end, Ok(StreamEnd::Cancelled)) {
            return Ok(h.stats);
        }
        h.flush();
        if let Some(e) = h.error {
            return Err(Error::Model(format!("{label}: {e}")));
        }
        let end = end?;
        if h.sent_bytes == 0 && !h.closed {
            if h.finish_reason.as_deref() == Some("content_filter") {
                return Err(Error::Model(format!(
                    "{label}: the reply was blocked by the service's content filter"
                )));
            }
            if end == StreamEnd::Eof && !h.saw_finish {
                return Err(Error::Model(format!(
                    "{label} closed the stream without sending a reply"
                )));
            }
        }
        Ok(h.stats)
    }

    async fn warm(&self) {
        if self.cfg.model.is_empty() && self.discovered.get().is_none() {
            // Asking for the model list opens the connection as a side effect.
            if self.resolve_model().await.is_ok() {
                return;
            }
        }
        self.ep.warm().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_core::model::Message;
    use std::sync::Arc;

    fn provider(cfg: ProviderConfig) -> OpenAiCompat {
        OpenAiCompat::new(&cfg).unwrap()
    }

    fn request() -> ModelRequest {
        ModelRequest {
            system: "be quick".into(),
            messages: vec![
                Message {
                    role: ChatRole::User,
                    parts: vec![
                        Part::Text("screen".into()),
                        Part::Image {
                            mime: "image/png",
                            data: Arc::new(vec![1, 2, 3]),
                        },
                    ],
                },
                Message::assistant("click 3"),
            ],
            max_tokens: 256,
            temperature: 0.2,
        }
    }

    fn body_of(p: &OpenAiCompat, req: &ModelRequest) -> Value {
        let st = p.session.lock().clone();
        let msgs = p.messages(req);
        serde_json::from_slice(&p.body("m", &msgs, req, &st).unwrap()).unwrap()
    }

    #[test]
    fn openai_body_uses_completion_tokens_and_lowest_effort() {
        let p = provider(ProviderConfig::preset(Service::OpenAi).with_api_key("k"));
        let b = body_of(&p, &request());
        assert_eq!(b["model"], "m");
        assert_eq!(b["stream"], true);
        assert_eq!(b["max_completion_tokens"], 256);
        assert!(b.get("max_tokens").is_none());
        assert!(b.get("temperature").is_none());
        assert_eq!(b["reasoning_effort"], "none");
        assert_eq!(
            b["stream_options"],
            json!({ "include_usage": true, "include_obfuscation": false })
        );
        assert_eq!(
            b["messages"][0],
            json!({ "role": "system", "content": "be quick" })
        );
        // Vision is on for the OpenAI preset: the image is a data URL part.
        assert_eq!(
            b["messages"][1]["content"][0],
            json!({ "type": "text", "text": "screen" })
        );
        assert_eq!(
            b["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,AQID"
        );
        assert_eq!(
            b["messages"][2],
            json!({ "role": "assistant", "content": "click 3" })
        );
    }

    #[test]
    fn images_are_dropped_without_vision_and_speed_changes_fields() {
        let p = provider(
            ProviderConfig::preset(Service::Groq)
                .with_api_key("k")
                .with_speed(Speed::Balanced),
        );
        let b = body_of(&p, &request());
        assert_eq!(
            b["messages"][1],
            json!({ "role": "user", "content": "screen" })
        );
        assert!(b.get("reasoning_effort").is_none());
        assert_eq!(b["temperature"], 0.2);
        assert_eq!(b["max_completion_tokens"], 256);

        let p = provider(
            ProviderConfig::preset(Service::Gemini)
                .with_api_key("k")
                .with_speed(Speed::Thorough),
        );
        assert_eq!(body_of(&p, &request())["reasoning_effort"], "high");
        let p = provider(ProviderConfig::preset(Service::Gemini).with_api_key("k"));
        let b = body_of(&p, &request());
        assert_eq!(b["reasoning_effort"], "minimal");
        assert_eq!(b["max_tokens"], 256);
    }

    #[test]
    fn extra_body_wins_and_null_removes() {
        let p = provider(
            ProviderConfig::preset(Service::OpenAi)
                .with_api_key("k")
                .with_body_field("reasoning_effort", json!("medium"))
                .with_body_field("service_tier", json!("fast"))
                .with_body_field("stream_options", Value::Null)
                .with_body_field("stream", json!(false)),
        );
        let b = body_of(&p, &request());
        assert_eq!(b["reasoning_effort"], "medium");
        assert_eq!(b["service_tier"], "fast");
        assert!(b.get("stream_options").is_none());
        assert_eq!(b["stream"], true);
        // A field the user set is never touched by the retry logic.
        assert!(!p.adjust("Unsupported value: 'reasoning_effort' does not support 'medium'"));
    }

    #[test]
    fn adjust_handles_the_known_complaints() {
        let p = provider(ProviderConfig::preset(Service::OpenAi).with_api_key("k"));
        // Effort steps down before it is dropped.
        assert!(p.adjust(
            "Unsupported value: 'reasoning_effort' does not support 'none' with this model."
        ));
        assert_eq!(p.quirks().fast_body["reasoning_effort"], "minimal");
        assert!(p.adjust("Unsupported value: 'reasoning_effort' does not support 'minimal'"));
        assert_eq!(p.quirks().fast_body["reasoning_effort"], "low");
        assert!(p.adjust("Unrecognized request argument supplied: reasoning_effort"));
        assert!(p.quirks().fast_body.is_empty());
        // Only the padding switch goes when it is the one named.
        assert!(p.adjust("Unknown parameter: 'stream_options.include_obfuscation'."));
        assert!(p.quirks().stream_usage);
        assert!(
            p.adjust("Unsupported parameter: 'max_completion_tokens'. Use 'max_tokens' instead.")
        );
        assert_eq!(p.quirks().max_tokens_field, MaxTokensField::MaxTokens);
        // The field name is switched once only.
        assert!(!p.adjust("Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead."));

        let p = provider(ProviderConfig::preset(Service::Vllm).with_model("q"));
        assert!(p.adjust("Unsupported value: 'temperature' does not support 0.2 with this model. Only the default (1) value is supported."));
        assert!(!p.quirks().temperature);
        assert!(p.adjust(r#"{"detail":[{"type":"extra_forbidden","loc":["body","stream_options"],"msg":"Extra inputs are not permitted"}]}"#));
        assert!(!p.quirks().stream_usage);
        assert!(p.adjust(r#"{"detail":[{"type":"extra_forbidden","loc":["body","chat_template_kwargs"],"msg":"Extra inputs are not permitted"}]}"#));
        assert!(p.quirks().fast_body.is_empty());
        // A content problem is not a field problem.
        assert!(!p.adjust("This model's maximum context length is 8192 tokens. However, your messages resulted in 9000 tokens."));
    }

    #[test]
    fn unnamed_complaint_drops_everything_once_and_undoes_on_failure() {
        let p = provider(ProviderConfig::preset(Service::Ollama).with_model("q"));
        assert!(p.adjust("invalid parameter in request"));
        assert!(p.quirks().fast_body.is_empty());
        assert!(!p.quirks().stream_usage);
        // The trial failed too: everything is put back.
        assert!(!p.adjust("invalid parameter in request"));
        assert_eq!(p.quirks().fast_body["reasoning_effort"], "none");
        assert!(p.quirks().stream_usage);
    }

    #[test]
    fn usage_shapes() {
        let s = stats_from_usage(
            &json!({"prompt_tokens": 1200, "completion_tokens": 34, "prompt_tokens_details": {"cached_tokens": 1024}}),
        );
        assert_eq!(
            (s.input_tokens, s.cached_input_tokens, s.output_tokens),
            (1200, 1024, 34)
        );
        let s = stats_from_usage(
            &json!({"prompt_tokens": 50, "completion_tokens": 5, "prompt_cache_hit_tokens": 40, "prompt_cache_miss_tokens": 10}),
        );
        assert_eq!(
            (s.input_tokens, s.cached_input_tokens, s.output_tokens),
            (50, 40, 5)
        );
        let s = stats_from_usage(
            &json!({"input_tokens": 9.0, "output_tokens": 2, "input_tokens_details": {"cached_tokens": null}}),
        );
        assert_eq!(
            (s.input_tokens, s.cached_input_tokens, s.output_tokens),
            (9, 0, 2)
        );
    }

    #[test]
    fn model_listing_shapes() {
        assert_eq!(
            pick_model(&json!({"data":[{"id":"nomic-embed-text"},{"id":"qwen3.5:9b"}]})).unwrap(),
            "qwen3.5:9b"
        );
        assert_eq!(pick_model(&json!({"models":[{"name":"a"}]})).unwrap(), "a");
        assert_eq!(pick_model(&json!(["x", "y"])).unwrap(), "x");
        assert!(pick_model(&json!({"data":[]})).is_none());
    }

    fn filtered(pieces: &[&str]) -> String {
        let mut f = ThinkFilter::new();
        let mut out = String::new();
        for p in pieces {
            f.push(p.to_string(), &mut |s| out.push_str(&s));
        }
        f.finish(&mut |s| out.push_str(&s));
        out
    }

    #[test]
    fn think_filter() {
        assert_eq!(filtered(&["click 1", "\ndone"]), "click 1\ndone");
        assert_eq!(
            filtered(&["<think>plan the click</think>\n\nclick 1"]),
            "click 1"
        );
        assert_eq!(
            filtered(&["\n<th", "ink>a", "b</th", "ink>", "\n", "cli", "ck 2"]),
            "click 2"
        );
        assert_eq!(filtered(&["<", "b>bold"]), "<b>bold");
        assert_eq!(filtered(&["<thin"]), "<thin");
        assert_eq!(filtered(&["<think>never closed"]), "");
        assert_eq!(
            filtered(&["<think>h\u{e9}\u{1F600}\u{e9}", "\u{1F600}</think>ok"]),
            "ok"
        );
        // Text that does not start with a block passes through at once.
        let mut f = ThinkFilter::new();
        let mut got = Vec::new();
        f.push("c".to_string(), &mut |s| got.push(s));
        assert_eq!(got, vec!["c".to_string()]);
    }
}
