// The streaming recogniser: OpenAI's Realtime API in transcription mode, over one WebSocket
// that is opened ahead of time and reused from one utterance to the next.
//
// Audio is sent as it is captured and text comes back while the person is still speaking.
// Each pause closes a segment (a "commit"), so by the time the turn ends, most of it is
// already confirmed and the final text arrives sooner.
//
// Invariants: one utterance at a time per connection; a connection that may still receive
// text for an abandoned utterance is closed, never reused; if the connection drops in the
// middle of an utterance, the audio so far is replayed once on a new one; the key is sent
// only in the Authorization header and never appears in an error.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::stt::{SttEvent, Transcriber, Utterance};
use crate::vad::Vad;
use crate::SAMPLE_RATE;

pub const OPENAI_URL: &str = "wss://api.openai.com/v1/realtime?intent=transcription";
pub const OPENAI_MODEL: &str = "gpt-live-transcribe";

/// A connection older than this is replaced before the next utterance (sessions have a
/// maximum length on the server).
const MAX_AGE: Duration = Duration::from_secs(25 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const SETUP_TIMEOUT: Duration = Duration::from_secs(6);
/// How long to wait for the last text after the speaker has finished.
#[cfg(not(test))]
const FINAL_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(test)]
const FINAL_TIMEOUT: Duration = Duration::from_millis(300);
const KEEPALIVE: Duration = Duration::from_secs(20);
/// The server refuses to close a segment holding less audio than this.
const MIN_SEGMENT_MS: u64 = 100;
/// An utterance longer than this is not kept for a replay.
const MAX_LOG_SAMPLES: usize = SAMPLE_RATE as usize * 120;

#[derive(Clone, Debug)]
pub struct RealtimeConfig {
    pub url: String,
    pub key: String,
    pub model: String,
    /// How long the recogniser may wait for context before it sends text: "minimal" is the
    /// fastest. Empty: the server's default.
    pub delay: String,
    /// Language code such as "en". Empty: detect.
    pub language: String,
    /// Words the recogniser should expect (app names, for example). Empty: none.
    pub prompt: String,
    /// Noise removal before recognition: "far_field" for a laptop's or a room's microphone,
    /// "near_field" for a headset. Empty: none.
    pub noise_reduction: String,
}

impl RealtimeConfig {
    pub fn openai(key: impl Into<String>) -> Self {
        Self {
            url: OPENAI_URL.into(),
            key: key.into(),
            model: OPENAI_MODEL.into(),
            delay: "minimal".into(),
            language: String::new(),
            prompt: String::new(),
            // The usual microphone is the computer's own, an arm's length away.
            noise_reduction: "far_field".into(),
        }
    }
}

pub struct Realtime {
    cfg: Arc<RealtimeConfig>,
    conn: Mutex<Option<Conn>>,
    next_id: AtomicU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Connecting,
    Ready,
    Dead,
}

#[derive(Clone)]
struct Conn {
    tx: mpsc::UnboundedSender<Cmd>,
    state: watch::Receiver<State>,
    busy: Arc<AtomicBool>,
    born: Instant,
}

enum Cmd {
    Begin {
        id: u64,
        events: mpsc::UnboundedSender<SttEvent>,
    },
    Audio {
        id: u64,
        samples: Vec<i16>,
    },
    Pause {
        id: u64,
    },
    Finish {
        id: u64,
    },
    Cancel {
        id: u64,
    },
}

impl Realtime {
    pub fn new(cfg: RealtimeConfig) -> Self {
        Self {
            cfg: Arc::new(cfg),
            conn: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    /// The connection to use for the next utterance, opening one when there is none that is
    /// alive, young enough and free.
    fn conn(&self, for_utterance: bool) -> Conn {
        let mut slot = self.conn.lock();
        if let Some(c) = slot.as_ref() {
            let alive = *c.state.borrow() != State::Dead && !c.tx.is_closed();
            let busy = c.busy.load(Ordering::Acquire);
            if alive && !(for_utterance && busy) && (busy || c.born.elapsed() < MAX_AGE) {
                return c.clone();
            }
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let (state_tx, state) = watch::channel(State::Connecting);
        let busy = Arc::new(AtomicBool::new(false));
        tokio::spawn(run(self.cfg.clone(), rx, state_tx, busy.clone()));
        let c = Conn {
            tx,
            state,
            busy,
            born: Instant::now(),
        };
        *slot = Some(c.clone());
        c
    }

    /// True when a connection is open and ready for the next utterance.
    pub fn is_warm(&self) -> bool {
        self.conn
            .lock()
            .as_ref()
            .is_some_and(|c| *c.state.borrow() == State::Ready && !c.tx.is_closed())
    }
}

#[async_trait]
impl Transcriber for Realtime {
    fn name(&self) -> String {
        format!("{} (streaming)", self.cfg.model)
    }

    fn streams(&self) -> bool {
        true
    }

    async fn warm(&self) {
        let mut state = self.conn(false).state;
        while *state.borrow() == State::Connecting {
            if state.changed().await.is_err() {
                break;
            }
        }
    }

    fn begin(&self, events: mpsc::UnboundedSender<SttEvent>) -> Box<dyn Utterance> {
        let conn = self.conn(true);
        conn.busy.store(true, Ordering::Release);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = conn.tx.send(Cmd::Begin { id, events });
        Box::new(Handle {
            id,
            tx: conn.tx,
            finished: false,
        })
    }
}

struct Handle {
    id: u64,
    tx: mpsc::UnboundedSender<Cmd>,
    finished: bool,
}

impl Utterance for Handle {
    fn push(&mut self, samples: &[i16]) {
        if !self.finished && !samples.is_empty() {
            let _ = self.tx.send(Cmd::Audio {
                id: self.id,
                samples: samples.to_vec(),
            });
        }
    }

    fn pause(&mut self) {
        if !self.finished {
            let _ = self.tx.send(Cmd::Pause { id: self.id });
        }
    }

    fn finish(&mut self) {
        if !self.finished {
            self.finished = true;
            let _ = self.tx.send(Cmd::Finish { id: self.id });
        }
    }

    fn cancel(&mut self) {
        self.finished = true;
        let _ = self.tx.send(Cmd::Cancel { id: self.id });
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.tx.send(Cmd::Cancel { id: self.id });
        }
    }
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Item {
    id: String,
    text: String,
    done: bool,
}

/// One utterance as the connection sees it.
struct Utt {
    id: u64,
    events: mpsc::UnboundedSender<SttEvent>,
    /// All of its audio, for one replay if the connection drops.
    log: Vec<i16>,
    vad: Vad,
    speech_since_commit: bool,
    samples_since_commit: u64,
    items: Vec<Item>,
    /// Segments closed whose text has not been confirmed yet.
    pending: u32,
    finishing: bool,
    deadline: Option<tokio::time::Instant>,
    retried: bool,
    last_partial: String,
}

impl Utt {
    fn new(id: u64, events: mpsc::UnboundedSender<SttEvent>) -> Self {
        Self {
            id,
            events,
            log: Vec::new(),
            vad: Vad::new(),
            speech_since_commit: false,
            samples_since_commit: 0,
            items: Vec::new(),
            pending: 0,
            finishing: false,
            deadline: None,
            retried: false,
            last_partial: String::new(),
        }
    }

    fn item(&mut self, id: &str) -> &mut Item {
        if let Some(i) = self.items.iter().position(|i| i.id == id) {
            return &mut self.items[i];
        }
        self.items.push(Item {
            id: id.to_string(),
            text: String::new(),
            done: false,
        });
        self.items.last_mut().unwrap()
    }

    fn text(&self) -> String {
        let mut out = String::new();
        for part in self.items.iter().map(|i| i.text.trim()) {
            if part.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(part);
        }
        out
    }

    /// Text has arrived for audio that is not in a closed segment yet.
    fn open_text(&self) -> bool {
        self.items
            .iter()
            .any(|i| !i.done && !i.text.trim().is_empty())
    }

    fn since_commit_ms(&self) -> u64 {
        self.samples_since_commit * 1000 / SAMPLE_RATE as u64
    }

    fn partial(&mut self) {
        let text = self.text();
        if text != self.last_partial {
            self.last_partial = text.clone();
            let _ = self.events.send(SttEvent::Partial(text));
        }
    }
}

enum Exit {
    /// Nobody holds the connection any more.
    Closed,
    /// It may still receive text for an utterance that was abandoned.
    Dirty,
    Lost(String),
}

async fn run(
    cfg: Arc<RealtimeConfig>,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    state: watch::Sender<State>,
    busy: Arc<AtomicBool>,
) {
    let mut carry: Option<Utt> = None;
    let reason = loop {
        let mut ws = match open(&cfg).await {
            Ok(ws) => ws,
            Err(e) => {
                if let Some(u) = carry.take() {
                    let _ = u.events.send(SttEvent::Error(e.clone()));
                }
                break e;
            }
        };
        let _ = state.send(State::Ready);
        let mut utt = carry.take();
        let mut exit = match utt.as_mut() {
            Some(u) => replay(u, &mut ws).await.err().map(Exit::Lost),
            None => None,
        };
        if exit.is_none() {
            exit = Some(serve(&mut ws, &mut rx, &mut utt, &busy).await);
        }
        let _ = ws.close(None).await;
        match exit.unwrap() {
            Exit::Closed => break "closed".to_string(),
            Exit::Dirty => break "the recogniser connection was closed".to_string(),
            Exit::Lost(e) => match utt.take() {
                Some(mut u) if !u.retried && u.log.len() <= MAX_LOG_SAMPLES => {
                    u.retried = true;
                    carry = Some(u);
                }
                Some(u) => {
                    let _ = u.events.send(SttEvent::Error(e.clone()));
                    break e;
                }
                None => break e,
            },
        }
    };
    let _ = state.send(State::Dead);
    busy.store(false, Ordering::Release);
    // Whatever is still addressed to this connection fails at once instead of waiting.
    while let Some(cmd) = rx.recv().await {
        if let Cmd::Begin { events, .. } = cmd {
            let _ = events.send(SttEvent::Error(reason.clone()));
        }
    }
}

/// Open the connection and set the session up for transcription.
async fn open(cfg: &RealtimeConfig) -> Result<Ws, String> {
    let mut req = cfg
        .url
        .as_str()
        .into_client_request()
        .map_err(|_| "the recogniser address is not valid".to_string())?;
    if !cfg.key.is_empty() {
        let value = HeaderValue::from_str(&format!("Bearer {}", cfg.key))
            .map_err(|_| "the recogniser key has characters that cannot be sent".to_string())?;
        req.headers_mut().insert("Authorization", value);
    }
    let connect = tokio_tungstenite::connect_async_with_config(req, None, true);
    let (mut ws, _) = match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Err(_) => return Err("the recogniser did not answer".into()),
        Ok(Err(e)) => {
            return Err(format!(
                "cannot reach the recogniser: {}",
                clean(&e.to_string(), cfg)
            ))
        }
        Ok(Ok(ok)) => ok,
    };

    let mut transcription = json!({ "model": cfg.model });
    if !cfg.delay.is_empty() {
        transcription["delay"] = json!(cfg.delay);
    }
    if !cfg.language.is_empty() {
        transcription["language"] = json!(cfg.language);
    }
    if !cfg.prompt.is_empty() {
        transcription["prompt"] = json!(cfg.prompt);
    }
    let mut input = json!({
        "format": { "type": "audio/pcm", "rate": SAMPLE_RATE },
        "transcription": transcription,
        // Segments are closed from this side, on the pauses we hear.
        "turn_detection": null,
    });
    if !cfg.noise_reduction.is_empty() {
        input["noise_reduction"] = json!({ "type": cfg.noise_reduction });
    }
    let update = json!({
        "type": "session.update",
        "session": {
            "type": "transcription",
            "audio": { "input": input },
        },
    });

    let setup = async {
        let mut sent = false;
        loop {
            let msg = match ws.next().await {
                Some(Ok(m)) => m,
                Some(Err(e)) => return Err(clean(&e.to_string(), cfg)),
                None => return Err("the recogniser closed the connection".to_string()),
            };
            let Message::Text(text) = msg else { continue };
            let Ok(ev) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            match ev["type"].as_str().unwrap_or("") {
                "session.created" if !sent => {
                    sent = true;
                    ws.send(Message::text(update.to_string()))
                        .await
                        .map_err(|e| clean(&e.to_string(), cfg))?;
                }
                "session.updated" => return Ok(()),
                "error" => {
                    let message = ev["error"]["message"].as_str().unwrap_or("refused");
                    return Err(format!("the recogniser refused: {}", clean(message, cfg)));
                }
                _ => {}
            }
        }
    };
    match tokio::time::timeout(SETUP_TIMEOUT, setup).await {
        Err(_) => Err("the recogniser did not finish setting up".into()),
        Ok(Err(e)) => Err(e),
        Ok(Ok(())) => Ok(ws),
    }
}

/// Send an utterance's audio again on a fresh connection.
async fn replay(u: &mut Utt, ws: &mut Ws) -> Result<(), String> {
    u.items.clear();
    u.pending = 0;
    u.last_partial.clear();
    u.samples_since_commit = 0;
    u.speech_since_commit = u.vad.heard_speech();
    let log = std::mem::take(&mut u.log);
    let mut result = Ok(());
    for piece in log.chunks(SAMPLE_RATE as usize) {
        if let Err(e) = append(ws, piece).await {
            result = Err(e);
            break;
        }
        u.samples_since_commit += piece.len() as u64;
    }
    u.log = log;
    result?;
    if u.finishing {
        finish(u, ws).await?;
    }
    Ok(())
}

async fn serve(
    ws: &mut Ws,
    rx: &mut mpsc::UnboundedReceiver<Cmd>,
    utt: &mut Option<Utt>,
    busy: &AtomicBool,
) -> Exit {
    let mut ping = tokio::time::interval(KEEPALIVE);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await;
    loop {
        // A replayed utterance may already be complete.
        if let Some(u) = utt.as_ref() {
            if u.finishing && u.pending == 0 {
                let u = utt.take().unwrap();
                let _ = u.events.send(SttEvent::Final(u.text()));
                busy.store(false, Ordering::Release);
            }
        }
        let deadline = utt.as_ref().and_then(|u| u.deadline);
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return Exit::Closed };
                match on_cmd(cmd, utt, ws).await {
                    Ok(true) => {}
                    Ok(false) => return Exit::Dirty,
                    Err(e) => return Exit::Lost(e),
                }
            }
            msg = ws.next() => match msg {
                Some(Ok(Message::Text(text))) => {
                    if let Some(u) = utt.as_mut() {
                        if let Err(e) = on_event(text.as_str(), u) {
                            let u = utt.take().unwrap();
                            let _ = u.events.send(SttEvent::Error(e));
                            return Exit::Dirty;
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | None => {
                    return Exit::Lost("the recogniser closed the connection".into())
                }
                Some(Ok(_)) => {}
                Some(Err(_)) => return Exit::Lost("the connection to the recogniser was lost".into()),
            },
            _ = ping.tick() => {
                if ws.send(Message::Ping(Vec::new().into())).await.is_err() {
                    return Exit::Lost("the connection to the recogniser was lost".into());
                }
            }
            _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                let u = utt.take().unwrap();
                let _ = u.events.send(SttEvent::Error("the recogniser did not answer in time".into()));
                return Exit::Dirty;
            }
        }
    }
}

/// Returns false when the connection must not be used again.
async fn on_cmd(cmd: Cmd, utt: &mut Option<Utt>, ws: &mut Ws) -> Result<bool, String> {
    match cmd {
        Cmd::Begin { id, events } => {
            if utt.is_some() {
                // Should not happen (a busy connection is not handed out); never mix two.
                let _ = events.send(SttEvent::Error("the recogniser is busy".into()));
                return Ok(true);
            }
            *utt = Some(Utt::new(id, events));
        }
        Cmd::Audio { id, samples } => {
            let Some(u) = utt.as_mut().filter(|u| u.id == id && !u.finishing) else {
                return Ok(true);
            };
            if u.vad.push(&samples) {
                u.speech_since_commit = true;
            }
            u.samples_since_commit += samples.len() as u64;
            if u.log.len() <= MAX_LOG_SAMPLES {
                u.log.extend_from_slice(&samples);
            }
            append(ws, &samples).await?;
        }
        Cmd::Pause { id } => {
            let Some(u) = utt.as_mut().filter(|u| u.id == id && !u.finishing) else {
                return Ok(true);
            };
            if u.speech_since_commit && u.since_commit_ms() >= MIN_SEGMENT_MS {
                commit(u, ws).await?;
            }
        }
        Cmd::Finish { id } => {
            let Some(u) = utt.as_mut().filter(|u| u.id == id && !u.finishing) else {
                return Ok(true);
            };
            u.finishing = true;
            finish(u, ws).await?;
        }
        Cmd::Cancel { id } => {
            if utt.as_ref().is_some_and(|u| u.id == id) {
                let u = utt.take().unwrap();
                if u.pending > 0 || u.open_text() {
                    return Ok(false);
                }
                send(ws, json!({ "type": "input_audio_buffer.clear" })).await?;
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// The speaker has finished: close the last segment if it holds speech, else drop it.
async fn finish(u: &mut Utt, ws: &mut Ws) -> Result<(), String> {
    if (u.speech_since_commit || u.open_text()) && u.since_commit_ms() >= MIN_SEGMENT_MS {
        commit(u, ws).await?;
    } else if u.samples_since_commit > 0 {
        // Silence is never sent for recognition: recognisers invent words for it.
        send(ws, json!({ "type": "input_audio_buffer.clear" })).await?;
        u.samples_since_commit = 0;
    }
    u.deadline = Some(tokio::time::Instant::now() + FINAL_TIMEOUT);
    Ok(())
}

async fn commit(u: &mut Utt, ws: &mut Ws) -> Result<(), String> {
    send(ws, json!({ "type": "input_audio_buffer.commit" })).await?;
    u.pending += 1;
    u.speech_since_commit = false;
    u.samples_since_commit = 0;
    Ok(())
}

async fn append(ws: &mut Ws, samples: &[i16]) -> Result<(), String> {
    let audio =
        base64::engine::general_purpose::STANDARD.encode(crate::audio::samples_to_bytes(samples));
    send(
        ws,
        json!({ "type": "input_audio_buffer.append", "audio": audio }),
    )
    .await
}

async fn send(ws: &mut Ws, value: Value) -> Result<(), String> {
    ws.send(Message::text(value.to_string()))
        .await
        .map_err(|_| "the connection to the recogniser was lost".to_string())
}

/// Take in one server event. An error means the utterance cannot be recognised.
fn on_event(text: &str, u: &mut Utt) -> Result<(), String> {
    let Ok(ev) = serde_json::from_str::<Value>(text) else {
        return Ok(());
    };
    let item_id = ev["item_id"].as_str().unwrap_or("");
    match ev["type"].as_str().unwrap_or("") {
        "input_audio_buffer.committed" if !item_id.is_empty() => {
            u.item(item_id);
        }
        "conversation.item.input_audio_transcription.delta" if !item_id.is_empty() => {
            let delta = ev["delta"].as_str().unwrap_or("");
            let item = u.item(item_id);
            if !item.done {
                item.text.push_str(delta);
            }
            u.partial();
        }
        "conversation.item.input_audio_transcription.completed" if !item_id.is_empty() => {
            let transcript = ev["transcript"].as_str().unwrap_or("").to_string();
            let item = u.item(item_id);
            if !item.done {
                item.done = true;
                item.text = transcript;
                u.pending = u.pending.saturating_sub(1);
            }
            u.partial();
        }
        "conversation.item.input_audio_transcription.failed" => {
            let message = ev["error"]["message"]
                .as_str()
                .unwrap_or("recognition failed");
            return Err(format!("the recogniser failed: {}", scrub(message)));
        }
        "error" => {
            let code = ev["error"]["code"].as_str().unwrap_or("");
            if code == "input_audio_buffer_commit_empty" {
                // A segment turned out to hold no audio: nothing to wait for.
                u.pending = u.pending.saturating_sub(1);
            } else {
                let message = ev["error"]["message"].as_str().unwrap_or("error");
                return Err(format!("the recogniser reported: {}", scrub(message)));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Error text that is safe to show: no key, one line, not long.
fn clean(text: &str, cfg: &RealtimeConfig) -> String {
    let text = if cfg.key.is_empty() {
        text.to_string()
    } else {
        text.replace(&cfg.key, "[key]")
    };
    scrub(&text)
}

fn scrub(text: &str) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        // Anything shaped like a secret is dropped, whoever put it in the message.
        let secret = word.len() >= 20 && (word.starts_with("sk-") || word.starts_with("Bearer"));
        out.push_str(if secret { "[key]" } else { word });
    }
    out.chars().take(240).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use tokio::net::TcpListener;

    /// What the pretend recogniser saw and how it should behave.
    #[derive(Default)]
    struct Script {
        /// The text of each segment, in the order they are closed.
        segments: VecDeque<String>,
        /// Send the first word of a segment before it is closed, as a streaming model does.
        early_words: bool,
        /// Close the connection after this many audio messages (once).
        drop_after: Option<u32>,
        /// Never confirm a segment.
        silent: bool,
        // What happened:
        connections: u32,
        authorization: Vec<String>,
        setup: Vec<Value>,
        appended_samples: Vec<u64>,
        commits: u32,
        clears: u32,
    }

    async fn server(script: Arc<Mutex<Script>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let script = script.clone();
                tokio::spawn(async move {
                    let s2 = script.clone();
                    let callback =
                        move |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                              resp| {
                            let auth = req
                                .headers()
                                .get("Authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("")
                                .to_string();
                            s2.lock().authorization.push(auth);
                            Ok(resp)
                        };
                    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await
                    else {
                        return;
                    };
                    let conn = {
                        let mut s = script.lock();
                        s.connections += 1;
                        s.appended_samples.push(0);
                        s.connections
                    };
                    let _ = ws
                        .send(Message::text(
                            json!({"type": "session.created"}).to_string(),
                        ))
                        .await;
                    let mut appends = 0u32;
                    let mut item = 0u32;
                    let mut early_sent = false;
                    while let Some(Ok(msg)) = ws.next().await {
                        let Message::Text(text) = msg else { continue };
                        let ev: Value = serde_json::from_str(text.as_str()).unwrap();
                        let mut out: Vec<Value> = Vec::new();
                        match ev["type"].as_str().unwrap() {
                            "session.update" => {
                                script.lock().setup.push(ev["session"].clone());
                                out.push(json!({"type": "session.updated"}));
                            }
                            "input_audio_buffer.append" => {
                                appends += 1;
                                let bytes = base64::engine::general_purpose::STANDARD
                                    .decode(ev["audio"].as_str().unwrap())
                                    .unwrap();
                                let mut s = script.lock();
                                *s.appended_samples.last_mut().unwrap() += bytes.len() as u64 / 2;
                                if s.drop_after == Some(appends) {
                                    s.drop_after = None;
                                    return;
                                }
                                if s.early_words && !early_sent {
                                    if let Some(first) =
                                        s.segments.front().and_then(|t| t.split(' ').next())
                                    {
                                        early_sent = true;
                                        out.push(json!({
                                            "type": "conversation.item.input_audio_transcription.delta",
                                            "item_id": format!("c{conn}i{item}"), "delta": first,
                                        }));
                                    }
                                }
                            }
                            "input_audio_buffer.commit" => {
                                let mut s = script.lock();
                                s.commits += 1;
                                let id = format!("c{conn}i{item}");
                                item += 1;
                                let text = s.segments.pop_front().unwrap_or_default();
                                out.push(
                                    json!({"type": "input_audio_buffer.committed", "item_id": id}),
                                );
                                if !s.silent {
                                    let mut words = text.split(' ');
                                    if early_sent {
                                        words.next();
                                    }
                                    for w in words {
                                        out.push(json!({
                                            "type": "conversation.item.input_audio_transcription.delta",
                                            "item_id": id, "delta": format!(" {w}"),
                                        }));
                                    }
                                    out.push(json!({
                                        "type": "conversation.item.input_audio_transcription.completed",
                                        "item_id": id, "transcript": text,
                                    }));
                                }
                                early_sent = false;
                            }
                            "input_audio_buffer.clear" => script.lock().clears += 1,
                            _ => {}
                        }
                        for o in out {
                            if ws.send(Message::text(o.to_string())).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        format!("ws://{addr}/v1/realtime?intent=transcription")
    }

    fn script(segments: &[&str]) -> Arc<Mutex<Script>> {
        Arc::new(Mutex::new(Script {
            segments: segments.iter().map(|s| s.to_string()).collect(),
            ..Script::default()
        }))
    }

    fn recogniser(url: String) -> Realtime {
        Realtime::new(RealtimeConfig {
            url,
            key: "test-key-1234567890".into(),
            model: "test-model".into(),
            delay: "minimal".into(),
            language: String::new(),
            prompt: String::new(),
            noise_reduction: String::new(),
        })
    }

    fn speech(ms: u32) -> Vec<i16> {
        (0..SAMPLE_RATE * ms / 1000)
            .map(|i| {
                ((i as f32 / SAMPLE_RATE as f32 * 200.0 * std::f32::consts::TAU).sin() * 7000.0)
                    as i16
            })
            .collect()
    }

    fn silence(ms: u32) -> Vec<i16> {
        vec![0; (SAMPLE_RATE * ms / 1000) as usize]
    }

    async fn collect(rx: &mut mpsc::UnboundedReceiver<SttEvent>) -> Vec<SttEvent> {
        let mut out = Vec::new();
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("the recogniser went quiet")
                .expect("the recogniser hung up");
            let end = matches!(ev, SttEvent::Final(_) | SttEvent::Error(_));
            out.push(ev);
            if end {
                return out;
            }
        }
    }

    #[tokio::test]
    async fn one_utterance_streams_text_and_ends_with_the_final() {
        let s = script(&["open the calculator"]);
        let stt = recogniser(server(s.clone()).await);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        for piece in speech(400).chunks(crate::FRAME) {
            utt.push(piece);
        }
        utt.finish();
        let events = collect(&mut rx).await;
        assert_eq!(
            events.last().unwrap(),
            &SttEvent::Final("open the calculator".into())
        );
        assert!(
            events.contains(&SttEvent::Partial("open".into())),
            "{events:?}"
        );
        assert!(
            events.contains(&SttEvent::Partial("open the".into())),
            "{events:?}"
        );

        let s = s.lock();
        assert_eq!(s.authorization, ["Bearer test-key-1234567890"]);
        assert_eq!(s.setup.len(), 1);
        let input = &s.setup[0]["audio"]["input"];
        assert_eq!(s.setup[0]["type"], "transcription");
        assert_eq!(input["format"], json!({"type": "audio/pcm", "rate": 24000}));
        assert_eq!(
            input["transcription"],
            json!({"model": "test-model", "delay": "minimal"})
        );
        assert!(input["turn_detection"].is_null());
        assert_eq!(s.appended_samples, [9600], "every sample arrives, once");
        assert_eq!(s.commits, 1);
    }

    #[tokio::test]
    async fn the_connection_is_opened_ahead_and_reused() {
        let s = script(&["first", "second"]);
        let stt = recogniser(server(s.clone()).await);
        assert!(!stt.is_warm());
        stt.warm().await;
        assert!(stt.is_warm());
        for want in ["first", "second"] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut utt = stt.begin(tx);
            utt.push(&speech(300));
            utt.finish();
            assert_eq!(
                collect(&mut rx).await.last().unwrap(),
                &SttEvent::Final(want.into())
            );
        }
        assert_eq!(s.lock().connections, 1);
    }

    #[tokio::test]
    async fn each_pause_closes_a_segment_and_the_text_is_joined() {
        let s = script(&["open notes", "and make a list"]);
        let stt = recogniser(server(s.clone()).await);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&speech(300));
        utt.push(&silence(200));
        utt.pause();
        // A second pause with nothing new said closes nothing.
        utt.push(&silence(100));
        utt.pause();
        utt.push(&speech(300));
        utt.finish();
        let events = collect(&mut rx).await;
        assert_eq!(
            events.last().unwrap(),
            &SttEvent::Final("open notes and make a list".into())
        );
        assert!(
            events.contains(&SttEvent::Partial("open notes".into())),
            "{events:?}"
        );
        assert_eq!(s.lock().commits, 2);
    }

    #[tokio::test]
    async fn silence_is_dropped_not_recognised() {
        let s = script(&["hello"]);
        let stt = recogniser(server(s.clone()).await);
        // Nothing but silence: no segment, an empty final at once.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&silence(500));
        utt.finish();
        assert_eq!(collect(&mut rx).await, [SttEvent::Final(String::new())]);
        // Speech, a pause that closes it, then only silence until the end.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&speech(300));
        utt.push(&silence(200));
        utt.pause();
        utt.push(&silence(600));
        utt.finish();
        assert_eq!(
            collect(&mut rx).await.last().unwrap(),
            &SttEvent::Final("hello".into())
        );
        let s = s.lock();
        assert_eq!(s.commits, 1);
        assert_eq!(s.clears, 2);
        assert_eq!(s.connections, 1, "a clean connection is reused");
    }

    #[tokio::test]
    async fn text_that_arrives_before_a_segment_closes_is_shown_and_kept() {
        let s = script(&["turn on dark mode"]);
        s.lock().early_words = true;
        let stt = recogniser(server(s.clone()).await);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&speech(300));
        let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            first,
            SttEvent::Partial("turn".into()),
            "before any pause or end"
        );
        utt.finish();
        assert_eq!(
            collect(&mut rx).await.last().unwrap(),
            &SttEvent::Final("turn on dark mode".into())
        );
    }

    #[tokio::test]
    async fn a_dropped_connection_replays_the_audio_once() {
        let s = script(&["make a note"]);
        s.lock().drop_after = Some(3);
        let stt = recogniser(server(s.clone()).await);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        let audio = speech(500);
        for piece in audio.chunks(crate::FRAME * 5) {
            utt.push(piece);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        utt.finish();
        assert_eq!(
            collect(&mut rx).await.last().unwrap(),
            &SttEvent::Final("make a note".into())
        );
        let s = s.lock();
        assert_eq!(s.connections, 2);
        assert_eq!(
            *s.appended_samples.last().unwrap(),
            audio.len() as u64,
            "all of it again"
        );
    }

    #[tokio::test]
    async fn an_abandoned_utterance_never_leaks_into_the_next() {
        let s = script(&["old words", "new words"]);
        s.lock().early_words = true;
        let stt = recogniser(server(s.clone()).await);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&speech(300));
        assert_eq!(rx.recv().await, Some(SttEvent::Partial("old".into())));
        utt.cancel();
        drop(utt);
        s.lock().segments.pop_front();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&speech(300));
        utt.finish();
        let events = collect(&mut rx).await;
        assert_eq!(events.last().unwrap(), &SttEvent::Final("new words".into()));
        assert!(
            events.iter().all(|e| !format!("{e:?}").contains("old")),
            "{events:?}"
        );
        assert_eq!(
            s.lock().connections,
            2,
            "the used connection was not trusted again"
        );
    }

    #[tokio::test]
    async fn no_answer_is_an_error_not_a_hang() {
        let s = script(&["x"]);
        s.lock().silent = true;
        let stt = recogniser(server(s.clone()).await);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&speech(300));
        utt.finish();
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ev,
            SttEvent::Error("the recogniser did not answer in time".into())
        );
        // The connection is not trusted after that: the next utterance gets a new one.
        s.lock().silent = false;
        s.lock().segments.push_back("again".into());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&speech(300));
        utt.finish();
        assert_eq!(
            collect(&mut rx).await.last().unwrap(),
            &SttEvent::Final("again".into())
        );
        assert_eq!(s.lock().connections, 2);
    }

    #[tokio::test]
    async fn an_unreachable_recogniser_fails_fast_without_the_key() {
        let stt = recogniser("ws://127.0.0.1:9/v1/realtime".into());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut utt = stt.begin(tx);
        utt.push(&speech(200));
        utt.finish();
        let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let SttEvent::Error(e) = ev else {
            panic!("{ev:?}")
        };
        assert!(e.starts_with("cannot reach the recogniser"), "{e}");
        assert!(!e.contains("test-key"), "{e}");
        assert_eq!(
            scrub("bad key sk-proj-abcdefghijklmnopqrstuvwxyz given"),
            "bad key [key] given"
        );
    }
}
