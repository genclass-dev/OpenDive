// End-to-end tests of the network providers against an in-process fake HTTP server.
//
// Role: replay streams in the shapes the real services send (OpenAI chat completion chunks
// and Anthropic message events) over a real TCP socket, and check what the providers send,
// forward and report. No live API is called and no key is needed.
// Invariants: every server listens on 127.0.0.1 with a port the OS picks; each test has its
// own server; nothing here sleeps longer than a few hundred milliseconds.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use opendive_core::model::{ChatRole, Message, ModelProvider, ModelRequest, ModelStats, Part};
use opendive_core::Error;
use opendive_model::{build, Anthropic, OpenAiCompat, ProviderConfig, Service, Speed};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------------------
// The fake server
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Recorded {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

#[derive(Clone)]
enum Piece {
    /// Write these bytes as one chunk and flush.
    Bytes(Vec<u8>),
    /// Wait before the next piece.
    Sleep(Duration),
    /// Send nothing more and wait for the client to close the connection.
    Hang,
}

#[derive(Clone)]
enum Framing {
    /// `Transfer-Encoding: chunked`, connection kept alive.
    Chunked,
    /// No length: the body ends when the server closes the connection.
    UntilClose,
}

#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: &'static str,
    headers: Vec<(&'static str, String)>,
    pieces: Vec<Piece>,
    framing: Framing,
}

impl Reply {
    fn sse(pieces: Vec<Piece>) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            headers: vec![],
            pieces,
            framing: Framing::Chunked,
        }
    }
    fn sse_text(body: &str) -> Self {
        Self::sse(vec![Piece::Bytes(body.as_bytes().to_vec())])
    }
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: vec![],
            pieces: vec![Piece::Bytes(body.to_string().into_bytes())],
            framing: Framing::Chunked,
        }
    }
    fn until_close(mut self) -> Self {
        self.framing = Framing::UntilClose;
        self
    }
    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_string()));
        self
    }
}

type Script = dyn Fn(&Recorded, usize) -> Reply + Send + Sync;

struct Fake {
    port: u16,
    requests: Arc<Mutex<Vec<Recorded>>>,
    connections: Arc<AtomicUsize>,
    /// Set when the client closed a connection the server was holding open (`Piece::Hang`).
    hang_closed: Arc<AtomicBool>,
    hang_notify: Arc<Notify>,
}

impl Fake {
    /// Start a server. `script` gets each request and its index (0 for the first POST or GET;
    /// HEAD requests are answered 200 by the server itself and not counted).
    async fn start<F>(script: F) -> Fake
    where
        F: Fn(&Recorded, usize) -> Reply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let fake = Fake {
            port,
            requests: Arc::new(Mutex::new(Vec::new())),
            connections: Arc::new(AtomicUsize::new(0)),
            hang_closed: Arc::new(AtomicBool::new(false)),
            hang_notify: Arc::new(Notify::new()),
        };
        let script: Arc<Script> = Arc::new(script);
        let counter = Arc::new(AtomicUsize::new(0));
        let (requests, connections) = (fake.requests.clone(), fake.connections.clone());
        let (hang_closed, hang_notify) = (fake.hang_closed.clone(), fake.hang_notify.clone());
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                connections.fetch_add(1, Ordering::SeqCst);
                let _ = sock.set_nodelay(true);
                tokio::spawn(serve(
                    sock,
                    script.clone(),
                    counter.clone(),
                    requests.clone(),
                    hang_closed.clone(),
                    hang_notify.clone(),
                ));
            }
        });
        fake
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().clone()
    }

    fn posts(&self) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == "POST")
            .collect()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    async fn wait_for_hang_close(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while !self.hang_closed.load(Ordering::SeqCst) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let _ = tokio::time::timeout(
                left.min(Duration::from_millis(20)),
                self.hang_notify.notified(),
            )
            .await;
        }
        true
    }
}

async fn read_request(sock: &mut TcpStream, buf: &mut Vec<u8>) -> Option<Recorded> {
    let header_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let mut tmp = [0u8; 8192];
        match sock.read(&mut tmp).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < header_end + len {
        let mut tmp = [0u8; 8192];
        match sock.read(&mut tmp).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    }
    let body = buf[header_end..header_end + len].to_vec();
    buf.drain(..header_end + len);
    Some(Recorded {
        method,
        path,
        headers,
        body,
    })
}

async fn serve(
    mut sock: TcpStream,
    script: Arc<Script>,
    counter: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Recorded>>>,
    hang_closed: Arc<AtomicBool>,
    hang_notify: Arc<Notify>,
) {
    let mut buf = Vec::new();
    loop {
        let Some(req) = read_request(&mut sock, &mut buf).await else {
            return;
        };
        requests.lock().push(req.clone());
        if req.method == "HEAD" {
            if sock
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                .await
                .is_err()
            {
                return;
            }
            continue;
        }
        let index = counter.fetch_add(1, Ordering::SeqCst);
        let reply = script(&req, index);
        let reason = match reply.status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            429 => "Too Many Requests",
            503 => "Service Unavailable",
            _ => "Status",
        };
        let mut head = format!(
            "HTTP/1.1 {} {}\r\ncontent-type: {}\r\n",
            reply.status, reason, reply.content_type
        );
        for (k, v) in &reply.headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        let chunked = matches!(reply.framing, Framing::Chunked);
        head.push_str(if chunked {
            "transfer-encoding: chunked\r\n\r\n"
        } else {
            "connection: close\r\n\r\n"
        });
        if sock.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        for piece in &reply.pieces {
            match piece {
                Piece::Bytes(b) => {
                    let mut frame = Vec::with_capacity(b.len() + 16);
                    if chunked {
                        frame.extend_from_slice(format!("{:x}\r\n", b.len()).as_bytes());
                        frame.extend_from_slice(b);
                        frame.extend_from_slice(b"\r\n");
                    } else {
                        frame.extend_from_slice(b);
                    }
                    if sock.write_all(&frame).await.is_err() || sock.flush().await.is_err() {
                        return;
                    }
                }
                Piece::Sleep(d) => tokio::time::sleep(*d).await,
                Piece::Hang => {
                    // Wait for the client to go away. A read that ends or fails means it did.
                    let mut tmp = [0u8; 64];
                    let gone =
                        tokio::time::timeout(Duration::from_secs(5), sock.read(&mut tmp)).await;
                    if matches!(gone, Ok(Ok(0)) | Ok(Err(_))) {
                        hang_closed.store(true, Ordering::SeqCst);
                        hang_notify.notify_waiters();
                    }
                    return;
                }
            }
        }
        if chunked {
            if sock.write_all(b"0\r\n\r\n").await.is_err() {
                return;
            }
        } else {
            let _ = sock.shutdown().await;
            return;
        }
    }
}

// ---------------------------------------------------------------------------------------
// Stream fixtures in the services' shapes
// ---------------------------------------------------------------------------------------

fn oa_chunk(delta: Value, finish: Option<&str>) -> String {
    let c = json!({
        "id": "chatcmpl-B9MHDbslfkBeAs8l4bebGdFOJ6PeG",
        "object": "chat.completion.chunk",
        "created": 1797300000u64,
        "model": "test-model",
        "system_fingerprint": "fp_1",
        "choices": [{ "index": 0, "delta": delta, "logprobs": null, "finish_reason": finish }],
        "usage": null
    });
    format!("data: {c}\n\n")
}

fn oa_usage(prompt: u32, cached: u32, completion: u32) -> String {
    let c = json!({
        "id": "chatcmpl-B9MHDbslfkBeAs8l4bebGdFOJ6PeG",
        "object": "chat.completion.chunk",
        "created": 1797300000u64,
        "model": "test-model",
        "choices": [],
        "usage": {
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": prompt + completion,
            "prompt_tokens_details": { "cached_tokens": cached, "audio_tokens": 0 },
            "completion_tokens_details": { "reasoning_tokens": 0 }
        }
    });
    format!("data: {c}\n\n")
}

/// A complete OpenAI-style stream for the given text pieces.
fn oa_stream(pieces: &[&str], usage: Option<(u32, u32, u32)>) -> String {
    let mut s = oa_chunk(
        json!({ "role": "assistant", "content": "", "refusal": null }),
        None,
    );
    for p in pieces {
        s.push_str(&oa_chunk(json!({ "content": p }), None));
    }
    s.push_str(&oa_chunk(json!({}), Some("stop")));
    if let Some((p, c, o)) = usage {
        s.push_str(&oa_usage(p, c, o));
    }
    s.push_str("data: [DONE]\n\n");
    s
}

fn an_event(name: &str, data: Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

/// A complete Anthropic-style stream: one thinking block (which must not be forwarded), then
/// a text block with the given pieces.
fn an_stream(pieces: &[&str], stop_reason: &str) -> String {
    let mut s = an_event(
        "message_start",
        json!({"type":"message_start","message":{"id":"msg_01XFDUDYJgAACzvnptvVoYEL","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[],"stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":12,"cache_creation_input_tokens":300,"cache_read_input_tokens":2000,"output_tokens":1}}}),
    );
    s.push_str(&an_event("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}})));
    s.push_str(&an_event("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"secret plan"}})));
    s.push_str(&an_event("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCg=="}})));
    s.push_str(&an_event(
        "content_block_stop",
        json!({"type":"content_block_stop","index":0}),
    ));
    s.push_str(&an_event(
        "content_block_start",
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
    ));
    s.push_str(&an_event("ping", json!({"type":"ping"})));
    for p in pieces {
        s.push_str(&an_event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":p}}),
        ));
    }
    s.push_str(&an_event(
        "content_block_stop",
        json!({"type":"content_block_stop","index":1}),
    ));
    s.push_str(&an_event(
        "message_delta",
        json!({"type":"message_delta","delta":{"stop_reason":stop_reason,"stop_sequence":null},"usage":{"output_tokens":42}}),
    ));
    s.push_str(&an_event("message_stop", json!({"type":"message_stop"})));
    s
}

/// Cut `bytes` into pieces of `size` bytes, each written and flushed on its own (the socket
/// has TCP_NODELAY), with a short pause now and then so the client reads them in many parts.
fn dribble(bytes: &[u8], size: usize) -> Vec<Piece> {
    let mut out = Vec::new();
    for (i, c) in bytes.chunks(size).enumerate() {
        out.push(Piece::Bytes(c.to_vec()));
        if i % 6 == 5 {
            out.push(Piece::Sleep(Duration::from_millis(1)));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------

fn request(text: &str) -> ModelRequest {
    ModelRequest {
        system: "You operate a computer.".into(),
        messages: vec![Message::user(text)],
        max_tokens: 200,
        temperature: 0.2,
    }
}

fn openai_cfg(fake: &Fake) -> ProviderConfig {
    ProviderConfig::custom(fake.base())
        .with_model("test-model")
        .with_api_key("sk-test-123")
}

fn anthropic_cfg(fake: &Fake) -> ProviderConfig {
    ProviderConfig::preset(Service::Anthropic)
        .with_base_url(fake.base())
        .with_api_key("sk-ant-test-456")
}

fn drain(rx: &mut UnboundedReceiver<String>) -> Vec<String> {
    let mut v = Vec::new();
    while let Ok(p) = rx.try_recv() {
        v.push(p);
    }
    v
}

async fn run(
    p: &dyn ModelProvider,
    req: ModelRequest,
) -> (opendive_core::Result<ModelStats>, Vec<String>) {
    let (tx, mut rx) = unbounded_channel();
    let res = p.stream(req, tx, CancellationToken::new()).await;
    (res, drain(&mut rx))
}

/// A finished response hands its connection back once the end of its body was read. That
/// normally happens before `stream` returns; on a loaded machine it can take a moment longer.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(30)).await;
}

fn triple(s: ModelStats) -> (u32, u32, u32) {
    (s.input_tokens, s.cached_input_tokens, s.output_tokens)
}

// ---------------------------------------------------------------------------------------
// OpenAI-compatible wire format
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_stream_text_usage_and_request_shape() {
    let fake = Fake::start(|_, _| {
        // Comment lines, CRLF line endings and a keep-alive, as OpenRouter and others send.
        let mut body = String::from(": OPENROUTER PROCESSING\r\n\r\n");
        body.push_str(
            &oa_stream(&["click", " 12", "\ndone"], Some((1532, 1408, 9))).replace('\n', "\r\n"),
        );
        Reply::sse_text(&body)
    })
    .await;
    let cfg = openai_cfg(&fake)
        .with_header("X-OpenRouter-Title", "OpenDive")
        .with_body_field("seed", json!(7));
    let p = build(&cfg).unwrap();
    assert_eq!(p.id(), "custom:test-model");
    let (res, pieces) = run(p.as_ref(), request("the screen")).await;
    assert_eq!(pieces, vec!["click", " 12", "\ndone"]);
    assert_eq!(triple(res.unwrap()), (1532, 1408, 9));

    let posts = fake.posts();
    assert_eq!(posts.len(), 1);
    let r = &posts[0];
    assert_eq!(r.path, "/v1/chat/completions");
    assert_eq!(r.headers["authorization"], "Bearer sk-test-123");
    assert_eq!(r.headers["content-type"], "application/json");
    assert_eq!(r.headers["x-openrouter-title"], "OpenDive");
    let b = r.json();
    assert_eq!(b["model"], "test-model");
    assert_eq!(b["stream"], true);
    assert_eq!(b["stream_options"], json!({ "include_usage": true }));
    assert_eq!(b["max_tokens"], 200);
    assert_eq!(b["temperature"], 0.2);
    assert_eq!(b["seed"], 7);
    assert_eq!(
        b["messages"],
        json!([
            { "role": "system", "content": "You operate a computer." },
            { "role": "user", "content": "the screen" }
        ])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_utf8_and_lines_split_across_network_chunks() {
    // Multi-byte text; every chunk boundary falls somewhere else, including inside characters.
    let pieces = [
        "h\u{e9}llo ",
        "\u{4e16}\u{754c} ",
        "\u{1F600}\u{1F680}",
        " fin",
    ];
    for size in [1usize, 2, 3, 5, 7, 11] {
        let body = oa_stream(&pieces, Some((10, 0, 4)));
        let fake = Fake::start(move |_, _| Reply::sse(dribble(body.as_bytes(), size))).await;
        let p = build(&openai_cfg(&fake)).unwrap();
        let (res, got) = run(p.as_ref(), request("x")).await;
        assert_eq!(got, pieces, "chunk size {size}");
        assert_eq!(triple(res.unwrap()), (10, 0, 4), "chunk size {size}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_last_event_without_newline_and_without_done() {
    // The server closes the connection right after the last byte: no blank line, no [DONE].
    let mut body = oa_chunk(json!({ "content": "one" }), None);
    body.push_str(&oa_chunk(json!({ "content": " two" }), Some("stop")));
    let body = body.trim_end().to_string();
    assert!(!body.ends_with('\n'));
    let fake = Fake::start(move |_, _| Reply::sse_text(&body).until_close()).await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    assert_eq!(got, vec!["one", " two"]);
    assert_eq!(triple(res.unwrap()), (0, 0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_text_is_forwarded_before_the_stream_ends() {
    // The first piece must reach the channel while the server is still holding the rest.
    let fake = Fake::start(|_, _| {
        Reply::sse(vec![
            // No blank line after this data line yet: the line alone must be enough.
            Piece::Bytes(
                oa_chunk(json!({ "content": "first" }), None)
                    .trim_end()
                    .as_bytes()
                    .to_vec(),
            ),
            Piece::Bytes(b"\n".to_vec()),
            Piece::Sleep(Duration::from_millis(400)),
            Piece::Bytes(format!("\n{}", oa_stream(&[" second"], None)).into_bytes()),
        ])
    })
    .await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (tx, mut rx) = unbounded_channel();
    let started = Instant::now();
    let task =
        tokio::spawn(async move { p.stream(request("x"), tx, CancellationToken::new()).await });
    let first = tokio::time::timeout(Duration::from_millis(300), rx.recv())
        .await
        .expect("first piece in time");
    assert_eq!(first.as_deref(), Some("first"));
    assert!(started.elapsed() < Duration::from_millis(300));
    task.await.unwrap().unwrap();
    assert!(started.elapsed() >= Duration::from_millis(400));
    assert_eq!(drain(&mut rx), vec![" second"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_http_400_on_an_optional_field_is_retried_once_and_remembered() {
    let fake = Fake::start(|req, _| {
        let b = req.json();
        if b.get("stream_options").is_some() {
            return Reply::json(
                400,
                json!({"error":{"message":"Unrecognized request argument supplied: stream_options","type":"invalid_request_error","param":null,"code":null}}),
            );
        }
        if b.get("temperature").is_some() {
            return Reply::json(
                400,
                json!({"error":{"message":"Unsupported value: 'temperature' does not support 0.2 with this model. Only the default (1) value is supported.","type":"invalid_request_error","param":"temperature","code":"unsupported_value"}}),
            );
        }
        if b.get("max_tokens").is_some() {
            return Reply::json(
                400,
                json!({"error":{"message":"Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.","type":"invalid_request_error","param":"max_tokens","code":"unsupported_parameter"}}),
            );
        }
        Reply::sse_text(&oa_stream(&["ok"], None))
    })
    .await;
    let p = OpenAiCompat::new(&openai_cfg(&fake)).unwrap();
    let (res, got) = run(&p, request("x")).await;
    res.unwrap();
    assert_eq!(got, vec!["ok"]);
    // One rejected attempt per field, then the accepted one.
    let posts = fake.posts();
    assert_eq!(posts.len(), 4);
    let last = posts[3].json();
    assert!(last.get("stream_options").is_none());
    assert!(last.get("temperature").is_none());
    assert!(last.get("max_tokens").is_none());
    assert_eq!(last["max_completion_tokens"], 200);

    // The corrections last for the session: the next request is right the first time.
    let (res, got) = run(&p, request("y")).await;
    res.unwrap();
    assert_eq!(got, vec!["ok"]);
    assert_eq!(fake.posts().len(), 5);
    let q = p.quirks();
    assert!(!q.stream_usage && !q.temperature);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_http_400_that_is_not_about_a_field_is_reported_at_once() {
    let fake = Fake::start(|_, _| {
        Reply::json(
            400,
            json!({"error":{"message":"This model's maximum context length is 8192 tokens. However, your messages resulted in 9000 tokens.","type":"invalid_request_error","code":"context_length_exceeded"}}),
        )
    })
    .await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    assert!(got.is_empty());
    let err = res.unwrap_err();
    let text = err.to_string();
    assert!(matches!(err, Error::Model(_)));
    assert!(
        text.contains("HTTP 400") && text.contains("maximum context length"),
        "{text}"
    );
    assert_eq!(fake.posts().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_http_401_names_the_status_and_the_servers_message() {
    let fake = Fake::start(|_, _| {
        Reply::json(
            401,
            json!({"error":{"message":"Incorrect API key provided: sk-te*******123. You can find your API key at https://platform.openai.com/account/api-keys.","type":"invalid_request_error","param":null,"code":"invalid_api_key"}}),
        )
    })
    .await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    assert!(got.is_empty());
    let err = res.unwrap_err();
    assert!(matches!(err, Error::Model(_)));
    let text = err.to_string();
    assert!(
        text.contains("custom returned HTTP 401 Unauthorized"),
        "{text}"
    );
    assert!(text.contains("Incorrect API key provided"), "{text}");
    assert!(text.contains("check the API key"), "{text}");
    // Our own copy of the key is never in an error.
    assert!(!text.contains("sk-test-123"), "{text}");
    assert_eq!(fake.posts().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_cancel_in_the_middle_of_a_stream_drops_the_connection() {
    let fake = Fake::start(|_, _| {
        Reply::sse(vec![
            Piece::Bytes(
                oa_chunk(json!({ "role": "assistant", "content": "" }), None).into_bytes(),
            ),
            Piece::Bytes(oa_chunk(json!({ "content": "click 4" }), None).into_bytes()),
            Piece::Bytes(oa_chunk(json!({ "content": "\ntype " }), None).into_bytes()),
            Piece::Hang,
        ])
    })
    .await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (tx, mut rx) = unbounded_channel();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { p.stream(request("x"), tx, c2).await });
    assert_eq!(rx.recv().await.as_deref(), Some("click 4"));
    assert_eq!(rx.recv().await.as_deref(), Some("\ntype "));
    let cancelled_at = Instant::now();
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_millis(500), task)
        .await
        .expect("stream returns promptly")
        .unwrap();
    let returned_in = cancelled_at.elapsed();
    println!("cancel returned in {returned_in:?}");
    // Cancelled is not an error: the statistics known so far come back.
    assert_eq!(triple(res.unwrap()), (0, 0, 0));
    assert!(
        returned_in < Duration::from_millis(100),
        "took {returned_in:?}"
    );
    assert!(
        fake.wait_for_hang_close(Duration::from_secs(2)).await,
        "the server never saw the connection close"
    );
    assert!(rx.recv().await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_dropped_receiver_stops_the_stream() {
    let fake = Fake::start(|_, _| {
        Reply::sse(vec![
            Piece::Bytes(oa_chunk(json!({ "content": "one" }), None).into_bytes()),
            Piece::Sleep(Duration::from_millis(50)),
            Piece::Bytes(oa_chunk(json!({ "content": "two" }), None).into_bytes()),
            Piece::Hang,
        ])
    })
    .await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (tx, mut rx) = unbounded_channel();
    let task =
        tokio::spawn(async move { p.stream(request("x"), tx, CancellationToken::new()).await });
    assert_eq!(rx.recv().await.as_deref(), Some("one"));
    drop(rx);
    let res = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("stream returns")
        .unwrap();
    assert!(res.is_ok());
    assert!(
        fake.wait_for_hang_close(Duration::from_secs(2)).await,
        "the connection stayed open"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_cancel_before_the_server_answers() {
    let fake =
        Fake::start(|_, _| Reply::sse(vec![Piece::Sleep(Duration::from_secs(3)), Piece::Hang]))
            .await;
    // The reply head is only written after the script returns, so hold it back with a slow
    // first piece: the client is still waiting for the first body byte when it cancels.
    let p = build(&openai_cfg(&fake)).unwrap();
    let (tx, _rx) = unbounded_channel();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { p.stream(request("x"), tx, c2).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_millis(500), task)
        .await
        .expect("returns promptly")
        .unwrap();
    assert!(res.is_ok());

    // Already cancelled: nothing is sent at all.
    let before = fake.posts().len();
    let p = build(&openai_cfg(&fake)).unwrap();
    let (tx, _rx) = unbounded_channel();
    let cancel = CancellationToken::new();
    cancel.cancel();
    p.stream(request("x"), tx, cancel).await.unwrap();
    assert_eq!(fake.posts().len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_usage_variants() {
    // Groq's older placement, DeepSeek's cache field, and a server that sends no usage.
    let groq = format!(
        "{}{}data: {}\n\ndata: [DONE]\n\n",
        oa_chunk(json!({ "content": "a" }), None),
        oa_chunk(json!({}), Some("stop")),
        json!({"id":"x","object":"chat.completion.chunk","choices":[],"x_groq":{"id":"req_1","usage":{"queue_time":0.01,"prompt_tokens":77,"completion_tokens":3,"total_tokens":80}}})
    );
    let deepseek = format!(
        "{}data: {}\n\ndata: [DONE]\n\n",
        oa_chunk(json!({ "content": "a" }), None),
        json!({"id":"x","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":""},"finish_reason":"stop"}],
               "usage":{"prompt_tokens":500,"completion_tokens":6,"total_tokens":506,"prompt_cache_hit_tokens":448,"prompt_cache_miss_tokens":52}})
    );
    let none = oa_stream(&["a"], None);
    for (body, want) in [
        (groq, (77, 0, 3)),
        (deepseek, (500, 448, 6)),
        (none, (0, 0, 0)),
    ] {
        let fake = Fake::start(move |_, _| Reply::sse_text(&body)).await;
        let p = build(&openai_cfg(&fake)).unwrap();
        let (res, got) = run(p.as_ref(), request("x")).await;
        assert_eq!(got, vec!["a"]);
        assert_eq!(triple(res.unwrap()), want);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_reasoning_is_not_forwarded() {
    // Reasoning in its own delta fields, then a <think> block inside the content.
    let mut body = String::new();
    body.push_str(&oa_chunk(
        json!({ "role": "assistant", "content": null, "reasoning_content": "let me think" }),
        None,
    ));
    body.push_str(&oa_chunk(json!({ "reasoning": "more thinking", "reasoning_details": [{"type":"reasoning.text","text":"x"}] }), None));
    body.push_str(&oa_chunk(json!({ "content": "<th" }), None));
    body.push_str(&oa_chunk(
        json!({ "content": "ink>where is the button" }),
        None,
    ));
    body.push_str(&oa_chunk(json!({ "content": "?</think>\n\ncl" }), None));
    body.push_str(&oa_chunk(json!({ "content": "ick 7" }), None));
    body.push_str(&oa_chunk(json!({}), Some("stop")));
    body.push_str("data: [DONE]\n\n");
    let fake = Fake::start(move |_, _| Reply::sse_text(&body)).await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    res.unwrap();
    assert_eq!(got.concat(), "click 7");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_error_inside_a_stream_is_an_error() {
    let body = format!(
        "{}data: {}\n\n",
        oa_chunk(json!({ "content": "par" }), None),
        json!({"id":"x","object":"chat.completion.chunk","error":{"code":502,"message":"Provider returned error: upstream overloaded"},"choices":[{"index":0,"delta":{"content":""},"finish_reason":"error"}]})
    );
    let fake = Fake::start(move |_, _| Reply::sse_text(&body)).await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    assert_eq!(got, vec!["par"]);
    let text = res.unwrap_err().to_string();
    assert!(text.contains("upstream overloaded"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_server_that_ignores_streaming_still_works() {
    let fake = Fake::start(|_, _| {
        Reply::json(
            200,
            json!({"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"whole reply"},"finish_reason":"stop"}],
                   "usage":{"prompt_tokens":20,"completion_tokens":2,"total_tokens":22}}),
        )
    })
    .await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    assert_eq!(got, vec!["whole reply"]);
    assert_eq!(triple(res.unwrap()), (20, 0, 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_images_are_data_urls_only_with_vision() {
    let fake = Fake::start(|_, _| Reply::sse_text(&oa_stream(&["ok"], None))).await;
    let mut req = request("x");
    req.messages[0].parts.push(Part::Image {
        mime: "image/jpeg",
        data: Arc::new(vec![0xFF, 0xD8, 0xFF, 0xE0]),
    });

    let p = build(&openai_cfg(&fake).with_vision(true)).unwrap();
    assert!(p.supports_vision());
    run(p.as_ref(), req.clone()).await.0.unwrap();
    let p = build(&openai_cfg(&fake)).unwrap();
    assert!(!p.supports_vision());
    run(p.as_ref(), req).await.0.unwrap();

    let posts = fake.posts();
    assert_eq!(
        posts[0].json()["messages"][1]["content"],
        json!([
            { "type": "text", "text": "x" },
            { "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,/9j/4A==" } }
        ])
    );
    assert_eq!(posts[1].json()["messages"][1]["content"], "x");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_server_is_asked_for_its_model_and_warm_opens_the_connection() {
    let fake = Fake::start(|req, _| {
        if req.method == "GET" {
            assert_eq!(req.path, "/v1/models");
            return Reply::json(200, json!({"object":"list","data":[{"id":"nomic-embed-text:latest","object":"model"},{"id":"qwen3.5:9b","object":"model"}]}));
        }
        Reply::sse_text(&oa_stream(&["hi"], Some((5, 0, 1))))
    })
    .await;
    let cfg = ProviderConfig::preset(Service::Ollama).with_base_url(fake.base());
    let p = OpenAiCompat::new(&cfg).unwrap();
    assert_eq!(p.id(), "ollama:auto");
    p.warm().await;
    assert_eq!(p.id(), "ollama:qwen3.5:9b");
    assert_eq!(fake.connections(), 1);

    let (res, got) = run(&p, request("x")).await;
    assert_eq!(got, vec!["hi"]);
    res.unwrap();
    settle().await;
    let (res, _) = run(&p, request("y")).await;
    res.unwrap();

    // The model list was fetched once, both requests used it, and every request travelled on
    // the connection that warm() opened.
    let all = fake.requests();
    assert_eq!(all.iter().filter(|r| r.method == "GET").count(), 1);
    let posts = fake.posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].json()["model"], "qwen3.5:9b");
    assert_eq!(posts[0].json()["reasoning_effort"], "none");
    assert!(!posts[0].headers.contains_key("authorization"));
    assert_eq!(fake.connections(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_with_a_configured_model_opens_the_connection_the_request_reuses() {
    let fake = Fake::start(|_, _| Reply::sse_text(&oa_stream(&["hi"], None))).await;
    let p = build(&openai_cfg(&fake)).unwrap();
    p.warm().await;
    assert_eq!(fake.connections(), 1);
    assert_eq!(fake.requests()[0].method, "HEAD");
    for _ in 0..3 {
        run(p.as_ref(), request("x")).await.0.unwrap();
        settle().await;
    }
    assert_eq!(fake.posts().len(), 3);
    assert_eq!(
        fake.connections(),
        1,
        "requests after warm() must reuse its connection"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overloaded_server_gets_one_more_attempt() {
    let fake = Fake::start(|_, i| {
        if i == 0 {
            Reply::json(503, json!({"error":{"message":"The engine is currently overloaded","type":"server_error"}}))
        } else {
            Reply::sse_text(&oa_stream(&["ok"], None))
        }
    })
    .await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    res.unwrap();
    assert_eq!(got, vec!["ok"]);
    assert_eq!(fake.posts().len(), 2);

    // Twice in a row is reported, with the rate-limit hint when that is the reason.
    let fake = Fake::start(|_, _| {
        Reply::json(429, json!({"error":{"message":"Rate limit reached for requests","type":"requests","code":"rate_limit_exceeded"}}))
            .header("retry-after", "20")
    })
    .await;
    let p = build(&openai_cfg(&fake)).unwrap();
    let text = run(p.as_ref(), request("x"))
        .await
        .0
        .unwrap_err()
        .to_string();
    assert!(
        text.contains("HTTP 429") && text.contains("retry after 20 s"),
        "{text}"
    );
    assert_eq!(fake.posts().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreachable_local_server_says_so() {
    // A port nothing listens on: bind, read the port, drop the listener.
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let cfg = ProviderConfig::preset(Service::Ollama)
        .with_base_url(format!("http://127.0.0.1:{port}/v1"));
    let p = build(&cfg).unwrap();
    let text = run(p.as_ref(), request("x"))
        .await
        .0
        .unwrap_err()
        .to_string();
    assert!(
        text.contains("ollama") && text.contains("OPENDIVE_MODEL"),
        "{text}"
    );
    let cfg = cfg.with_model("m");
    let p = build(&cfg).unwrap();
    let text = run(p.as_ref(), request("x"))
        .await
        .0
        .unwrap_err()
        .to_string();
    assert!(
        text.contains("could not reach ollama at 127.0.0.1"),
        "{text}"
    );
    assert!(text.contains("is the local server running?"), "{text}");
}

// ---------------------------------------------------------------------------------------
// Anthropic wire format
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_stream_text_usage_and_request_shape() {
    let fake =
        Fake::start(|_, _| Reply::sse_text(&an_stream(&["click", " 12", "\ndone"], "end_turn")))
            .await;
    let p = build(&anthropic_cfg(&fake)).unwrap();
    assert_eq!(p.id(), "anthropic:claude-haiku-5-5");
    let mut req = request("screen 2");
    req.messages.insert(0, Message::assistant("click 3"));
    req.messages.insert(0, Message::user("screen 1"));
    let (res, pieces) = run(p.as_ref(), req).await;
    assert_eq!(pieces, vec!["click", " 12", "\ndone"]);
    // 12 uncached + 300 written to the cache + 2000 read from it.
    assert_eq!(triple(res.unwrap()), (2312, 2000, 42));

    let posts = fake.posts();
    assert_eq!(posts.len(), 1);
    let r = &posts[0];
    assert_eq!(r.path, "/v1/messages");
    assert_eq!(r.headers["x-api-key"], "sk-ant-test-456");
    assert_eq!(r.headers["anthropic-version"], "2026-10-21");
    assert!(!r.headers.contains_key("authorization"));
    assert!(!r.headers.contains_key("anthropic-beta"));
    let b = r.json();
    assert_eq!(b["model"], "claude-haiku-5-5");
    assert_eq!(b["max_tokens"], 200);
    assert_eq!(b["stream"], true);
    assert!(b.get("temperature").is_none());
    assert_eq!(
        b["system"],
        json!([{ "type": "text", "text": "You operate a computer.", "cache_control": { "type": "ephemeral" } }])
    );
    assert_eq!(
        b["messages"],
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "screen 1" }] },
            { "role": "assistant", "content": [{ "type": "text", "text": "click 3" }] },
            { "role": "user", "content": [{ "type": "text", "text": "screen 2", "cache_control": { "type": "ephemeral" } }] }
        ])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_utf8_and_lines_split_across_network_chunks() {
    let pieces = [
        "h\u{e9}llo ",
        "\u{4e16}\u{754c} ",
        "\u{1F600}\u{1F680}",
        " fin",
    ];
    for size in [1usize, 3, 4, 13] {
        // CRLF line endings for good measure.
        let body = an_stream(&pieces, "end_turn").replace('\n', "\r\n");
        let fake = Fake::start(move |_, _| Reply::sse(dribble(body.as_bytes(), size))).await;
        let p = build(&anthropic_cfg(&fake)).unwrap();
        let (res, got) = run(p.as_ref(), request("x")).await;
        assert_eq!(got, pieces, "chunk size {size}");
        assert_eq!(triple(res.unwrap()), (2312, 2000, 42), "chunk size {size}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_http_400_on_an_optional_field_is_retried_once_and_remembered() {
    let fake = Fake::start(|req, _| {
        let b = req.json();
        if b.get("thinking").is_some() {
            return Reply::json(
                400,
                json!({"type":"error","error":{"type":"invalid_request_error","message":"thinking: type \"disabled\" is not supported for this model"},"request_id":"req_011CSHoEeqs5C35K2UUqR7Fy"}),
            );
        }
        Reply::sse_text(&an_stream(&["ok"], "end_turn"))
    })
    .await;
    let p = build(&anthropic_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    res.unwrap();
    assert_eq!(got, vec!["ok"]);
    let posts = fake.posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].json()["thinking"], json!({ "type": "disabled" }));
    assert!(posts[1].json().get("thinking").is_none());
    assert_eq!(posts[1].json()["output_config"], json!({ "effort": "low" }));

    run(p.as_ref(), request("y")).await.0.unwrap();
    let posts = fake.posts();
    assert_eq!(posts.len(), 3);
    assert!(posts[2].json().get("thinking").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_http_401_names_the_status_and_the_servers_message() {
    let fake = Fake::start(|_, _| {
        Reply::json(
            401,
            json!({"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"},"request_id":"req_011CSHoEeqs5C35K2UUqR7Fy"}),
        )
    })
    .await;
    let p = build(&anthropic_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    assert!(got.is_empty());
    let err = res.unwrap_err();
    assert!(matches!(err, Error::Model(_)));
    let text = err.to_string();
    assert_eq!(
        text,
        "model error: anthropic returned HTTP 401 Unauthorized: invalid x-api-key (authentication_error) (check the API key)"
    );
    assert_eq!(fake.posts().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_cancel_in_the_middle_of_a_stream_drops_the_connection() {
    let full = an_stream(&["click 4", "\ntype "], "end_turn");
    let cut = full
        .find("event: content_block_stop\ndata: {\"index\":1")
        .unwrap_or_else(|| {
            // Key order inside the JSON is serde_json's; find the second content_block_stop.
            let first = full.find("event: content_block_stop").unwrap();
            first + 1 + full[first + 1..].find("event: content_block_stop").unwrap()
        });
    let head = full[..cut].to_string();
    let fake = Fake::start(move |_, _| {
        Reply::sse(vec![Piece::Bytes(head.clone().into_bytes()), Piece::Hang])
    })
    .await;
    let p = build(&anthropic_cfg(&fake)).unwrap();
    let (tx, mut rx) = unbounded_channel();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let task = tokio::spawn(async move { p.stream(request("x"), tx, c2).await });
    assert_eq!(rx.recv().await.as_deref(), Some("click 4"));
    assert_eq!(rx.recv().await.as_deref(), Some("\ntype "));
    let cancelled_at = Instant::now();
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_millis(500), task)
        .await
        .expect("stream returns promptly")
        .unwrap();
    let returned_in = cancelled_at.elapsed();
    println!("cancel returned in {returned_in:?}");
    // What message_start reported is known even though the reply never finished.
    assert_eq!(triple(res.unwrap()), (2312, 2000, 1));
    assert!(
        returned_in < Duration::from_millis(100),
        "took {returned_in:?}"
    );
    assert!(
        fake.wait_for_hang_close(Duration::from_secs(2)).await,
        "the server never saw the connection close"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_refusal_stream_error_and_truncation_are_errors() {
    // A declined request: HTTP 200, stop_reason "refusal".
    let refusal = {
        let mut s = an_event(
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[],"stop_reason":null,"usage":{"input_tokens":30,"output_tokens":0}}}),
        );
        s.push_str(&an_event(
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_sequence":null,"stop_details":{"type":"refusal","category":"cyber","explanation":null}},"usage":{"output_tokens":0}}),
        ));
        s.push_str(&an_event("message_stop", json!({"type":"message_stop"})));
        s
    };
    let fake = Fake::start(move |_, _| Reply::sse_text(&refusal)).await;
    let p = build(&anthropic_cfg(&fake)).unwrap();
    let text = run(p.as_ref(), request("x"))
        .await
        .0
        .unwrap_err()
        .to_string();
    assert!(
        text.contains("declined this request (refusal: cyber)"),
        "{text}"
    );

    // An error event in the middle of a stream.
    let overloaded = {
        let full = an_stream(&["par"], "end_turn");
        let cut = full.find("event: message_delta").unwrap();
        format!(
            "{}{}",
            &full[..cut],
            an_event(
                "error",
                json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}})
            )
        )
    };
    let fake = Fake::start(move |_, _| Reply::sse_text(&overloaded)).await;
    let p = build(&anthropic_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    assert_eq!(got, vec!["par"]);
    let text = res.unwrap_err().to_string();
    assert!(text.contains("Overloaded (overloaded_error)"), "{text}");

    // The connection closes before message_stop.
    let truncated = {
        let full = an_stream(&["par"], "end_turn");
        full[..full.find("event: message_delta").unwrap()].to_string()
    };
    let fake = Fake::start(move |_, _| Reply::sse_text(&truncated).until_close()).await;
    let p = build(&anthropic_cfg(&fake)).unwrap();
    let (res, got) = run(p.as_ref(), request("x")).await;
    assert_eq!(got, vec!["par"]);
    let text = res.unwrap_err().to_string();
    assert!(text.contains("before the reply was complete"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_images_fallbacks_and_speed() {
    let fake = Fake::start(|_, _| Reply::sse_text(&an_stream(&["ok"], "end_turn"))).await;
    let mut req = request("x");
    req.messages[0].parts.push(Part::Image {
        mime: "image/png",
        data: Arc::new(vec![0x89, 0x50, 0x4E, 0x47]),
    });
    assert_eq!(req.messages[0].role, ChatRole::User);

    // Default model with vision.
    let p = build(&anthropic_cfg(&fake)).unwrap();
    run(p.as_ref(), req.clone()).await.0.unwrap();
    // A model with server-side refusal fallbacks, pointed at a gateway: no fallback field.
    let p = Anthropic::new(
        &anthropic_cfg(&fake)
            .with_model("claude-opus-5-5")
            .with_speed(Speed::Thorough),
    )
    .unwrap();
    assert!(!p.uses_refusal_fallback());
    run(&p, req).await.0.unwrap();

    let posts = fake.posts();
    let content = &posts[0].json()["messages"][0]["content"];
    assert_eq!(content[0], json!({ "type": "text", "text": "x" }));
    assert_eq!(
        content[1],
        json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw==" }, "cache_control": { "type": "ephemeral" } })
    );
    let second = posts[1].json();
    assert_eq!(second["model"], "claude-opus-5-5");
    assert_eq!(second["output_config"], json!({ "effort": "high" }));
    assert!(second.get("thinking").is_none());
    assert!(second.get("fallbacks").is_none());
    // Every Claude model reads images, so the picture goes to the chosen model too.
    assert_eq!(
        second["messages"][0]["content"].as_array().unwrap().len(),
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_providers_share_one_connection_pool_per_host() {
    // Two providers for the same host: the second reuses the first one's connection.
    let fake = Fake::start(|req, _| {
        if req.path.ends_with("/messages") {
            Reply::sse_text(&an_stream(&["a"], "end_turn"))
        } else {
            Reply::sse_text(&oa_stream(&["o"], None))
        }
    })
    .await;
    let a = build(&anthropic_cfg(&fake)).unwrap();
    let o = build(&openai_cfg(&fake)).unwrap();
    for _ in 0..2 {
        assert_eq!(run(a.as_ref(), request("x")).await.1, vec!["a"]);
        settle().await;
        assert_eq!(run(o.as_ref(), request("x")).await.1, vec!["o"]);
        settle().await;
    }
    assert_eq!(fake.posts().len(), 4);
    assert_eq!(fake.connections(), 1);
}
