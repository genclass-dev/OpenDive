// HTTP plumbing shared by the network providers.
//
// Role: one pooled client per process, request sending with cancellation, the retry loop for
// optional request fields a server rejects, error bodies turned into readable messages, and
// the loop that feeds a streaming body through the SSE parser.
// Invariants:
// - One `reqwest::Client` for remote hosts and one for this computer (no proxy), both shared
//   by every provider: connections are pooled, kept alive, and use HTTP/2 when the server
//   offers it over TLS. TCP_NODELAY is on.
// - Every await on the network races the cancellation token. On cancel the response is
//   dropped, which closes the connection (HTTP/1.1) or resets the stream (HTTP/2).
// - A stream that ended normally has the rest of its body drained in the background so the
//   connection goes back to the pool.
// - Error text never contains the API key: only the status, the server's own message and
//   the service name.

use std::sync::OnceLock;
use std::time::Duration;

use opendive_core::{Error, Result};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER,
};
use reqwest::{Client, Response, StatusCode};
use tokio_util::sync::CancellationToken;

use crate::config::{is_loopback, AuthStyle, Resolved};
use crate::sse::{SseEvent, SseParser};

/// Longest wait for a TCP and TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest silence inside one response. Local servers may load a model before the first
/// byte, so this is generous; cancellation, not this timeout, is what stops a turn.
const READ_TIMEOUT: Duration = Duration::from_secs(180);
/// How many times one request may be re-sent after the server rejected an optional field.
const MAX_FIELD_RETRIES: u32 = 5;
/// Largest error body read.
const MAX_ERROR_BODY: usize = 64 * 1024;

fn build_client(direct: bool) -> Result<Client> {
    let mut b = Client::builder()
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .pool_idle_timeout(Some(Duration::from_secs(300)))
        .pool_max_idle_per_host(8)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .http2_adaptive_window(true)
        .http2_keep_alive_interval(Some(Duration::from_secs(20)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .user_agent(concat!("opendive/", env!("CARGO_PKG_VERSION")));
    if direct {
        b = b.no_proxy();
    }
    b.build()
        .map_err(|e| Error::Model(format!("could not set up the HTTP client: {e}")))
}

/// The shared client. `direct` is the one for servers on this computer (never proxied).
pub(crate) fn client(direct: bool) -> Result<Client> {
    static REMOTE: OnceLock<Client> = OnceLock::new();
    static LOCAL: OnceLock<Client> = OnceLock::new();
    let cell = if direct { &LOCAL } else { &REMOTE };
    if let Some(c) = cell.get() {
        return Ok(c.clone());
    }
    let built = build_client(direct)?;
    Ok(cell.get_or_init(|| built).clone())
}

/// `base` + `/path`, keeping a query string on `base` and not repeating a path that is
/// already there (someone pasted the whole endpoint URL).
pub(crate) fn join_url(base: &str, path: &str) -> String {
    let (root, query) = match base.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (base, None),
    };
    let root = root.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    let mut url = if root.ends_with(&format!("/{path}")) {
        root.to_string()
    } else {
        format!("{root}/{path}")
    };
    if let Some(q) = query {
        if !q.is_empty() {
            url.push('?');
            url.push_str(q);
        }
    }
    url
}

/// One header added to a single request (for example a beta flag that goes with a body field).
pub(crate) type ExtraHeader = Option<(HeaderName, HeaderValue)>;
/// A request body and the header that goes with it.
pub(crate) type Outgoing = (Vec<u8>, ExtraHeader);

/// What opening a connection to a service showed.
#[derive(Clone, Debug)]
pub struct Probe {
    /// The protocol the server and client agreed on, for example "HTTP/2.0" or "HTTP/1.1".
    pub http_version: String,
    /// The status of the empty request. Any status means the server was reached; services
    /// usually answer 404 or 405 to it.
    pub status: u16,
    /// How long the request took, in microseconds. The first one includes the TCP and TLS
    /// handshakes; a second one shows the cost on the open connection.
    pub micros: u64,
}

/// One service endpoint: where requests go and the headers every request carries.
pub(crate) struct Endpoint {
    pub client: Client,
    pub url: String,
    pub base_url: String,
    pub headers: HeaderMap,
    /// Service name for messages ("openai", "ollama", ...).
    pub label: String,
    pub local: bool,
}

impl Endpoint {
    /// Build the endpoint for `path` under the configuration's base URL. `fixed` are the
    /// wire format's own headers; the configuration's headers replace them by name.
    pub(crate) fn new(cfg: &Resolved, path: &str, fixed: &[(&'static str, &str)]) -> Result<Self> {
        let local = is_loopback(&cfg.base_url);
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        for (name, value) in fixed {
            headers.insert(
                HeaderName::from_static(name),
                HeaderValue::from_str(value)
                    .map_err(|_| Error::Model(format!("invalid value for header {name}")))?,
            );
        }
        if !cfg.api_key.is_empty() {
            let bad_key = || {
                Error::Model(format!(
                    "{}: the API key contains characters that cannot be sent in a header",
                    cfg.service.name()
                ))
            };
            let (name, value) = match cfg.quirks.auth {
                AuthStyle::Bearer => (Some(AUTHORIZATION), format!("Bearer {}", cfg.api_key)),
                AuthStyle::XApiKey => (
                    Some(HeaderName::from_static("x-api-key")),
                    cfg.api_key.clone(),
                ),
                AuthStyle::ApiKeyHeader => (
                    Some(HeaderName::from_static("api-key")),
                    cfg.api_key.clone(),
                ),
                AuthStyle::None => (None, String::new()),
            };
            if let Some(name) = name {
                let mut v = HeaderValue::from_str(&value).map_err(|_| bad_key())?;
                v.set_sensitive(true);
                headers.insert(name, v);
            }
        }
        for (name, value) in &cfg.headers {
            let n = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| {
                Error::Model(format!(
                    "invalid header name \"{name}\" in the configuration"
                ))
            })?;
            let v = HeaderValue::from_str(value.trim()).map_err(|_| {
                Error::Model(format!(
                    "invalid value for header \"{name}\" in the configuration"
                ))
            })?;
            headers.insert(n, v);
        }
        Ok(Self {
            client: client(local)?,
            url: join_url(&cfg.base_url, path),
            base_url: cfg.base_url.clone(),
            headers,
            label: cfg.service.name().to_string(),
            local,
        })
    }

    /// Turn a transport failure into an error that says where and, for local servers, what to
    /// check.
    pub(crate) fn transport_error(&self, e: &reqwest::Error) -> Error {
        let host = crate::config::url_host(&self.base_url);
        if e.is_timeout() {
            return Error::Timeout(format!("{} at {} did not answer in time", self.label, host));
        }
        let mut msg = format!(
            "could not reach {} at {}: {}",
            self.label,
            host,
            root_cause(e)
        );
        if self.local && e.is_connect() {
            msg.push_str(" (is the local server running?)");
        }
        Error::Model(msg)
    }

    /// POST a JSON body. `Ok(None)` means the cancellation token fired first.
    pub(crate) async fn post(
        &self,
        body: Vec<u8>,
        extra: ExtraHeader,
        cancel: &CancellationToken,
    ) -> Result<Option<Response>> {
        let mut rb = self.client.post(&self.url).headers(self.headers.clone());
        if let Some((n, v)) = extra {
            rb = rb.header(n, v);
        }
        let send = rb.body(body).send();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(None),
            r = send => r.map(Some).map_err(|e| self.transport_error(&e)),
        }
    }

    /// GET a small JSON document under the base URL (model discovery).
    pub(crate) async fn get_json(&self, path: &str) -> Result<serde_json::Value> {
        let url = join_url(&self.base_url, path);
        let mut headers = self.headers.clone();
        headers.remove(CONTENT_TYPE);
        let resp = self
            .client
            .get(&url)
            .headers(headers)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| self.transport_error(&e))?;
        let status = resp.status();
        let retry_after = retry_after_secs(&resp);
        let bytes = read_capped(resp, 4 * 1024 * 1024).await;
        if !status.is_success() {
            return Err(Error::Model(describe_http_error(
                &self.label,
                status,
                &bytes,
                retry_after,
            )));
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| Error::Model(format!("{}: {} did not return JSON: {e}", self.label, url)))
    }

    /// Open the connection ahead of the first request: one tiny request whose answer is
    /// ignored. The TCP and TLS handshakes (and HTTP/2 setup) are done and the connection
    /// waits in the pool.
    pub(crate) async fn warm(&self) {
        let _ = self.probe().await;
    }

    /// The same tiny request as `warm`, reporting what was negotiated.
    pub(crate) async fn probe(&self) -> Result<Probe> {
        let started = opendive_core::clock::now_us();
        let mut headers = self.headers.clone();
        headers.remove(CONTENT_TYPE);
        let resp = self
            .client
            .head(&self.url)
            .headers(headers)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| self.transport_error(&e))?;
        let micros = opendive_core::clock::now_us().saturating_sub(started);
        Ok(Probe {
            http_version: format!("{:?}", resp.version()),
            status: resp.status().as_u16(),
            micros,
        })
    }

    /// Send a request, re-sending it when the server rejects an optional field.
    ///
    /// `build` makes the body from the current session state. `adjust` is given the status
    /// and body of a 400 or 422 answer and returns true when it changed the state so that
    /// another attempt makes sense. A dropped connection or an overloaded server gets one
    /// more attempt after a short pause. `Ok(None)` means cancelled.
    pub(crate) async fn open<B, A>(
        &self,
        cancel: &CancellationToken,
        mut build: B,
        mut adjust: A,
    ) -> Result<Option<Response>>
    where
        B: FnMut() -> Result<Outgoing>,
        A: FnMut(u16, &str) -> bool,
    {
        let mut field_retries = 0;
        let mut transient_retried = false;
        loop {
            let (body, extra) = build()?;
            let resp = match self.post(body, extra, cancel).await {
                Ok(Some(r)) => r,
                Ok(None) => return Ok(None),
                Err(e) => {
                    if !transient_retried && matches!(e, Error::Model(_)) {
                        transient_retried = true;
                        if pause(Duration::from_millis(150), cancel).await {
                            return Ok(None);
                        }
                        continue;
                    }
                    return Err(e);
                }
            };
            let status = resp.status();
            if status.is_success() {
                return Ok(Some(resp));
            }
            let retry_after = retry_after_secs(&resp);
            let bytes = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                b = read_capped(resp, MAX_ERROR_BODY) => b,
            };
            let code = status.as_u16();
            if (code == 400 || code == 422) && field_retries < MAX_FIELD_RETRIES {
                let text = String::from_utf8_lossy(&bytes);
                if adjust(code, &text) {
                    field_retries += 1;
                    continue;
                }
            }
            let overloaded = matches!(code, 500 | 502 | 503 | 529)
                || (code == 429 && retry_after.is_some_and(|s| s <= 2));
            if overloaded && !transient_retried {
                transient_retried = true;
                let wait = retry_after
                    .map(|s| Duration::from_secs(s.max(1)))
                    .unwrap_or(Duration::from_millis(300));
                if pause(wait, cancel).await {
                    return Ok(None);
                }
                continue;
            }
            return Err(Error::Model(describe_http_error(
                &self.label,
                status,
                &bytes,
                retry_after,
            )));
        }
    }
}

/// Sleep unless cancelled first. Returns true when cancelled.
async fn pause(d: Duration, cancel: &CancellationToken) -> bool {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(d) => false,
    }
}

fn root_cause(e: &reqwest::Error) -> String {
    let mut src: &dyn std::error::Error = e;
    while let Some(next) = src.source() {
        src = next;
    }
    let inner = src.to_string();
    let outer = e.without_url_ref();
    if inner == outer || inner.is_empty() {
        outer
    } else {
        format!("{outer}: {inner}")
    }
}

/// `reqwest::Error` text without the URL (which can carry a key in a query string).
trait WithoutUrl {
    fn without_url_ref(&self) -> String;
}

impl WithoutUrl for reqwest::Error {
    fn without_url_ref(&self) -> String {
        let text = self.to_string();
        match self.url() {
            Some(u) => text
                .replace(u.as_str(), "the server")
                .replace(" for url (the server)", ""),
            None => text,
        }
    }
}

fn retry_after_secs(resp: &Response) -> Option<u64> {
    resp.headers()
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()
        .map(|s| s.ceil() as u64)
}

/// Read at most `cap` bytes of a body; a failure part-way keeps what arrived.
async fn read_capped(mut resp: Response, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let read = async {
        while let Ok(Some(chunk)) = resp.chunk().await {
            let room = cap.saturating_sub(out.len());
            if chunk.len() >= room {
                out.extend_from_slice(&chunk[..room]);
                break;
            }
            out.extend_from_slice(&chunk);
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(10), read).await;
    out
}

/// The human-readable message inside an error body, whatever shape the service uses.
pub(crate) fn error_message(body: &[u8]) -> String {
    fn from_value(v: &serde_json::Value) -> Option<String> {
        use serde_json::Value;
        match v {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Value::Array(items) => {
                // Gemini wraps the error in an array; FastAPI lists validation problems.
                let parts: Vec<String> = items.iter().filter_map(from_value).collect();
                if parts.is_empty() {
                    None
                } else {
                    Some(parts.join("; "))
                }
            }
            Value::Object(o) => {
                if let Some(e) = o.get("error") {
                    if let Some(m) = from_value(e) {
                        // Anthropic and OpenAI put a machine-readable type next to it.
                        let kind = e
                            .get("type")
                            .or_else(|| e.get("code"))
                            .and_then(|t| t.as_str());
                        return Some(match kind {
                            Some(k) if !k.is_empty() && !m.contains(k) => format!("{m} ({k})"),
                            _ => m,
                        });
                    }
                }
                for key in ["message", "msg", "detail", "error_description", "errors"] {
                    if let Some(m) = o.get(key).and_then(from_value) {
                        // FastAPI validation entries say where: {"loc":["body","x"],"msg":..}
                        if let Some(loc) = o.get("loc").and_then(|l| l.as_array()) {
                            let path: Vec<String> = loc
                                .iter()
                                .map(|p| {
                                    p.as_str()
                                        .map(str::to_string)
                                        .unwrap_or_else(|| p.to_string())
                                })
                                .collect();
                            return Some(format!("{}: {m}", path.join(".")));
                        }
                        return Some(m);
                    }
                }
                None
            }
            _ => None,
        }
    }
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    let msg = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| from_value(&v))
        .unwrap_or_else(|| {
            if text.starts_with('<') {
                "the server sent an HTML page instead of an API answer".to_string()
            } else {
                text.to_string()
            }
        });
    truncate_chars(&msg, 600)
}

pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push_str("...");
        out
    }
}

/// "groq returned HTTP 401 Unauthorized: Invalid API Key (check the API key)".
pub(crate) fn describe_http_error(
    label: &str,
    status: StatusCode,
    body: &[u8],
    retry_after: Option<u64>,
) -> String {
    let reason = status.canonical_reason().unwrap_or("");
    let mut msg = format!("{label} returned HTTP {}", status.as_u16());
    if !reason.is_empty() {
        msg.push(' ');
        msg.push_str(reason);
    }
    let detail = error_message(body);
    if !detail.is_empty() {
        msg.push_str(": ");
        msg.push_str(&detail);
    }
    match status.as_u16() {
        401 | 403 => msg.push_str(" (check the API key)"),
        404 => msg.push_str(" (check the model id and the base URL)"),
        429 => match retry_after {
            Some(s) => msg.push_str(&format!(" (rate limited; retry after {s} s)")),
            None => msg.push_str(" (rate limited)"),
        },
        _ => {}
    }
    msg
}

/// Whether a response declares a server-sent-events body. Servers that ignore `stream: true`
/// answer with plain JSON instead.
pub(crate) fn is_json_body(resp: &Response) -> bool {
    resp.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.trim_start()
                .to_ascii_lowercase()
                .starts_with("application/json")
        })
}

/// What a wire format does with the events of a stream.
pub(crate) trait StreamHandler {
    /// One data offer (see `SseParser`). Return whether it was used.
    fn on_data(&mut self, ev: SseEvent<'_>) -> bool;
    /// True once the reply is over or nobody is listening: stop reading.
    fn finished(&self) -> bool;
    /// True when the receiver of the text went away: the reply is of no use any more.
    fn abandoned(&self) -> bool;
}

/// How reading a stream ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamEnd {
    /// The handler saw the end of the reply.
    Finished,
    /// The server closed the body.
    Eof,
    /// The cancellation token fired; the connection was dropped.
    Cancelled,
}

/// Read a streaming body chunk by chunk, feeding each through the SSE parser the moment it
/// arrives.
pub(crate) async fn pump<H: StreamHandler>(
    mut resp: Response,
    cancel: &CancellationToken,
    label: &str,
    handler: &mut H,
) -> Result<StreamEnd> {
    let mut parser = SseParser::new();
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                drop(resp);
                return Ok(StreamEnd::Cancelled);
            }
            c = resp.chunk() => c,
        };
        match chunk {
            Ok(Some(bytes)) => {
                parser.feed(&bytes, &mut |ev| handler.on_data(ev));
                if handler.abandoned() {
                    // Nobody reads the text: stop the server from generating more.
                    drop(resp);
                    return Ok(StreamEnd::Finished);
                }
                if handler.finished() {
                    release(resp).await;
                    return Ok(StreamEnd::Finished);
                }
            }
            Ok(None) => {
                parser.finish(&mut |ev| handler.on_data(ev));
                return Ok(if handler.finished() {
                    StreamEnd::Finished
                } else {
                    StreamEnd::Eof
                });
            }
            Err(e) => {
                // Whatever was complete has been delivered; the rest is lost.
                parser.finish(&mut |ev| handler.on_data(ev));
                if handler.finished() {
                    return Ok(StreamEnd::Finished);
                }
                if e.is_timeout() {
                    return Err(Error::Timeout(format!(
                        "{label} stopped sending in the middle of a reply"
                    )));
                }
                return Err(Error::Model(format!(
                    "the connection to {label} broke in the middle of a reply: {}",
                    root_cause(&e)
                )));
            }
        }
    }
}

/// The reply is complete but the body may have a few bytes left (the last chunk marker).
/// They have to be read for the connection to be reused. Usually they are already here, so
/// wait a moment for them; if the server is slower than that, finish in the background
/// instead of holding up the caller.
async fn release(mut resp: Response) {
    const GRACE: Duration = Duration::from_millis(3);
    async fn drain(resp: &mut Response) {
        while let Ok(Some(_)) = resp.chunk().await {}
    }
    if tokio::time::timeout(GRACE, drain(&mut resp)).await.is_ok() {
        return;
    }
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(2), drain(&mut resp)).await;
    });
}

/// Read a whole (non-streaming) body, racing cancellation. `Ok(None)` means cancelled.
pub(crate) async fn read_body(
    resp: Response,
    cancel: &CancellationToken,
    label: &str,
) -> Result<Option<Vec<u8>>> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Ok(None),
        b = resp.bytes() => match b {
            Ok(b) => Ok(Some(b.to_vec())),
            Err(e) => Err(Error::Model(format!("could not read the answer from {label}: {}", root_cause(&e)))),
        },
    }
}

/// Round a temperature to three decimals so 0.2f32 is sent as 0.2, not 0.20000000298.
pub(crate) fn tidy_temperature(t: f32) -> f64 {
    ((t as f64) * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_url_shapes() {
        assert_eq!(
            join_url("https://a.b/v1", "chat/completions"),
            "https://a.b/v1/chat/completions"
        );
        assert_eq!(
            join_url("https://a.b/v1/", "/chat/completions"),
            "https://a.b/v1/chat/completions"
        );
        assert_eq!(
            join_url("https://r.openai.azure.com/openai/deployments/d?api-version=2024-10-21", "chat/completions"),
            "https://r.openai.azure.com/openai/deployments/d/chat/completions?api-version=2024-10-21"
        );
        assert_eq!(
            join_url("http://h/v1/chat/completions", "chat/completions"),
            "http://h/v1/chat/completions"
        );
    }

    #[test]
    fn error_messages_from_every_shape() {
        let openai = br#"{"error":{"message":"Incorrect API key provided.","type":"invalid_request_error","code":"invalid_api_key"}}"#;
        assert_eq!(
            error_message(openai),
            "Incorrect API key provided. (invalid_request_error)"
        );
        let anthropic = br#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        assert_eq!(
            error_message(anthropic),
            "invalid x-api-key (authentication_error)"
        );
        assert_eq!(
            error_message(br#"{"error":"model 'x' not found"}"#),
            "model 'x' not found"
        );
        assert_eq!(
            error_message(br#"{"message":"Unauthorized","request_id":"1"}"#),
            "Unauthorized"
        );
        let fastapi = br#"{"detail":[{"type":"extra_forbidden","loc":["body","stream_options"],"msg":"Extra inputs are not permitted"}]}"#;
        assert_eq!(
            error_message(fastapi),
            "body.stream_options: Extra inputs are not permitted"
        );
        let gemini = br#"[{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT"}}]"#;
        assert_eq!(error_message(gemini), "API key not valid.");
        assert_eq!(error_message(b"plain text failure"), "plain text failure");
        assert_eq!(
            error_message(b"<html><body>502</body></html>"),
            "the server sent an HTML page instead of an API answer"
        );
        assert_eq!(error_message(b""), "");
    }

    #[test]
    fn http_error_text_names_status_and_message() {
        let text = describe_http_error(
            "groq",
            StatusCode::UNAUTHORIZED,
            br#"{"error":{"message":"Invalid API Key","type":"invalid_request_error"}}"#,
            None,
        );
        assert_eq!(text, "groq returned HTTP 401 Unauthorized: Invalid API Key (invalid_request_error) (check the API key)");
        let text = describe_http_error("openai", StatusCode::TOO_MANY_REQUESTS, b"{}", Some(7));
        assert!(
            text.starts_with("openai returned HTTP 429 Too Many Requests"),
            "{text}"
        );
        assert!(text.ends_with("(rate limited; retry after 7 s)"), "{text}");
    }

    #[test]
    fn temperature_is_tidy() {
        assert_eq!(tidy_temperature(0.2), 0.2);
        assert_eq!(tidy_temperature(0.0), 0.0);
        assert_eq!(tidy_temperature(1.0), 1.0);
    }
}
