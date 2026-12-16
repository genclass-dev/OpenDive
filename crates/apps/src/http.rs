// A small HTTP/1.1 reader and writer for the mini app server: one request per connection.
// Invariants: a request is read within fixed limits (head 16 KiB, 64 headers, target 2048
// bytes, body 64 KiB) and anything outside them gets a short plain answer; only GET, HEAD and
// POST are understood; a body needs a Content-Length, chunked bodies are refused; every
// response carries the Content-Security-Policy of the contract, `nosniff`, a same-origin
// resource policy and `Connection: close`; no Access-Control-Allow header is ever written; a
// response is sent within a time that grows with its size and no further.
//
// Why hand-written: the server speaks to one browser on this computer and serves a handful of
// routes. That needs a request line, a few headers and a length, which is less to get wrong
// and to keep up to date than a web framework and its dependencies.
//
// Why the policy is on every response and not only on the page: a worker takes its policy from
// the response of its own script. A module served without it could be started as a worker and
// would then be free to send data anywhere.

use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The promise to the user in one header: a mini app page can load code and send data only
/// from and to this server, so what the camera or microphone picks up cannot leave.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' blob:; worker-src 'self' blob:; connect-src 'self'; img-src 'self' data: blob:; media-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; font-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// The page every mini app runs in.
pub(crate) const SHELL_HTML: &str = include_str!("../web/shell.html");
/// The od object.
pub(crate) const SDK_JS: &str = include_str!("../web/sdk.js");
/// The timer worker.
pub(crate) const TICK_JS: &str = include_str!("../web/tick.js");
/// The pinned packages and models.
pub(crate) const VENDOR_JSON: &str = include_str!("../web/vendor.json");

pub(crate) const HEAD_MAX: usize = 16 * 1024;
pub(crate) const TARGET_MAX: usize = 2048;
pub(crate) const HEADERS_MAX: usize = 64;
/// The largest body the API takes.
pub const BODY_MAX: usize = 64 * 1024;

pub(crate) const TEXT: &str = "text/plain; charset=utf-8";
pub(crate) const HTML: &str = "text/html; charset=utf-8";
pub(crate) const JS: &str = "text/javascript; charset=utf-8";
pub(crate) const JSON: &str = "application/json; charset=utf-8";
pub(crate) const NO_STORE: &str = "no-store";
/// Kept by the browser, but checked with the server (by ETag) before each use.
pub(crate) const REVALIDATE: &str = "no-cache";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Head,
    Post,
}

/// A request that was read whole and is inside the limits.
#[derive(Debug)]
pub(crate) struct Request {
    pub method: Method,
    /// The path as sent, before any `?`.
    pub path: String,
    /// What followed the `?`, or nothing.
    pub query: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// A header's value. Names are matched in lower case.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The value of `key` in the query string, taken as it stands (nothing is decoded).
    pub(crate) fn query_value(&self, key: &str) -> Option<&str> {
        self.query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    }
}

/// A request that is answered with a status and one short line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub status: u16,
    pub text: &'static str,
}

const fn refuse(status: u16, text: &'static str) -> Refusal {
    Refusal { status, text }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// The client went away before a whole request arrived. Nothing to answer.
    Closed,
    Refused(Refusal),
}

struct Head {
    method: Method,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    length: Option<usize>,
    wants_continue: bool,
}

/// Read one request. The caller sets the time limit around this.
pub(crate) async fn read_request<S>(stream: &mut S) -> Result<Request, ReadError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = find(&buf, b"\r\n\r\n") {
            break at;
        }
        if buf.len() > HEAD_MAX {
            return Err(ReadError::Refused(refuse(
                431,
                "The request headers are too large.",
            )));
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(ReadError::Closed),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    if head_end > HEAD_MAX {
        return Err(ReadError::Refused(refuse(
            431,
            "The request headers are too large.",
        )));
    }
    let head = parse_head(&buf[..head_end]).map_err(ReadError::Refused)?;
    let mut body = buf.split_off(head_end + 4);

    let length = match (head.method, head.length) {
        (Method::Post, None) => {
            return Err(ReadError::Refused(refuse(
                411,
                "A POST needs a Content-Length.",
            )))
        }
        (Method::Post, Some(n)) if n > BODY_MAX => {
            return Err(ReadError::Refused(refuse(
                413,
                "The request body is too large.",
            )))
        }
        (Method::Post, Some(n)) => n,
        (_, None | Some(0)) => 0,
        (_, Some(_)) => {
            return Err(ReadError::Refused(refuse(
                400,
                "This request cannot have a body.",
            )))
        }
    };
    if head.wants_continue && body.len() < length {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
    }
    while body.len() < length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(ReadError::Closed),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    Ok(Request {
        method: head.method,
        path: head.path,
        query: head.query,
        headers: head.headers,
        body,
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The request line and the headers, checked.
fn parse_head(head: &[u8]) -> Result<Head, Refusal> {
    const BAD: Refusal = refuse(400, "The request is not valid HTTP.");
    let text = std::str::from_utf8(head).map_err(|_| BAD)?;
    // Visible ASCII, spaces and tabs only. A stray line break could split a header.
    let clean = |line: &str| {
        line.bytes()
            .all(|b| b == b'\t' || (0x20..0x7f).contains(&b))
    };
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(BAD)?;
    if !clean(request_line) {
        return Err(BAD);
    }

    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(BAD);
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(refuse(505, "Only HTTP/1.1 is spoken here."));
    }
    let method = match method {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        "POST" => Method::Post,
        _ => return Err(refuse(405, "Only GET, HEAD and POST are answered.")),
    };
    if target.len() > TARGET_MAX {
        return Err(refuse(414, "The address is too long."));
    }
    if !target.starts_with('/') || target.contains('#') || target.contains('\t') {
        return Err(BAD);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if !clean(line) || line.starts_with([' ', '\t']) {
            return Err(BAD);
        }
        let (name, value) = line.split_once(':').ok_or(BAD)?;
        let token = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
        if !token {
            return Err(BAD);
        }
        if headers.len() >= HEADERS_MAX {
            return Err(refuse(431, "The request has too many headers."));
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }

    let count = |name: &str| headers.iter().filter(|(n, _)| n == name).count();
    // Two of these would let two readers disagree about the request.
    if count("host") > 1 || count("content-length") > 1 {
        return Err(BAD);
    }
    if count("transfer-encoding") > 0 {
        return Err(refuse(501, "Chunked requests are not taken."));
    }
    let value = |name: &str| {
        headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    let length = match value("content-length") {
        None => None,
        Some(v) if !v.is_empty() && v.len() <= 10 && v.bytes().all(|b| b.is_ascii_digit()) => {
            Some(v.parse::<usize>().map_err(|_| BAD)?)
        }
        Some(_) => return Err(BAD),
    };
    let wants_continue = value("expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue"));
    Ok(Head {
        method,
        path: path.to_string(),
        query: query.to_string(),
        headers,
        length,
        wants_continue,
    })
}

/// What a response sends after its headers.
pub(crate) enum Body {
    None,
    Bytes(Vec<u8>),
    Fixed(&'static [u8]),
    /// `len` bytes of a file, from where it is positioned.
    File {
        file: std::fs::File,
        len: u64,
    },
}

impl Body {
    fn len(&self) -> u64 {
        match self {
            Body::None => 0,
            Body::Bytes(b) => b.len() as u64,
            Body::Fixed(b) => b.len() as u64,
            Body::File { len, .. } => *len,
        }
    }
}

pub(crate) struct Response {
    pub status: u16,
    pub content_type: &'static str,
    /// The Cache-Control value.
    pub cache: &'static str,
    /// Further headers. Names and values are fixed text or checked values, never raw input.
    pub extra: Vec<(&'static str, String)>,
    pub body: Body,
}

impl Response {
    /// A short plain answer.
    pub(crate) fn plain(status: u16, text: &str) -> Response {
        Response {
            status,
            content_type: TEXT,
            cache: NO_STORE,
            extra: Vec::new(),
            body: Body::Bytes(format!("{text}\n").into_bytes()),
        }
    }

    pub(crate) fn refusal(refusal: Refusal) -> Response {
        Response::plain(refusal.status, refusal.text)
    }

    pub(crate) fn json(status: u16, value: &serde_json::Value) -> Response {
        Response {
            status,
            content_type: JSON,
            cache: NO_STORE,
            extra: Vec::new(),
            body: Body::Bytes(value.to_string().into_bytes()),
        }
    }

    /// Text that is built into the program.
    pub(crate) fn fixed(content_type: &'static str, text: &'static str) -> Response {
        Response {
            status: 200,
            content_type,
            cache: NO_STORE,
            extra: Vec::new(),
            body: Body::Fixed(text.as_bytes()),
        }
    }

    pub(crate) fn with(mut self, name: &'static str, value: String) -> Response {
        self.extra.push((name, value));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        304 => "Not Modified",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        414 => "URI Too Long",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        _ => "Status",
    }
}

/// The status line and headers of a response, ready to send.
pub(crate) fn head_bytes(response: &Response) -> Vec<u8> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Cache-Control: {}\r\n\
         Content-Security-Policy: {}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Referrer-Policy: no-referrer\r\n\
         Connection: close\r\n",
        response.status,
        reason(response.status),
        response.content_type,
        response.cache,
        CONTENT_SECURITY_POLICY,
    );
    // "Not modified" has no body, and a length of zero would describe the wrong thing.
    if response.status != 304 {
        head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
    }
    for (name, value) in &response.extra {
        // A value with a line break would start a header of its own. None should get here.
        if value.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    head.push_str("\r\n");
    head.into_bytes()
}

/// How long a response may take to send.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pace {
    /// The longest one write may make no progress.
    pub step: Duration,
    /// The slowest a reader may take a response on average, in bytes a second.
    pub rate: u64,
}

impl Pace {
    /// The time a response with a body of `len` bytes gets from first byte to last.
    pub(crate) fn budget(&self, len: u64) -> Duration {
        self.step + Duration::from_millis(len.saturating_mul(1000) / self.rate.max(1))
    }
}

/// Send a response. Each write must make progress within `pace.step`, and the whole response
/// must be taken at `pace.rate` or faster, so a client that stops reading, or reads a large
/// file a few bytes at a time, cannot hold the connection for long. `head_only` is for HEAD.
pub(crate) async fn write_response<S>(
    stream: &mut S,
    response: Response,
    head_only: bool,
    pace: Pace,
) -> std::io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let budget = pace.budget(response.body.len());
    match tokio::time::timeout(budget, write_within(stream, response, head_only, pace.step)).await {
        Ok(done) => done,
        Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

async fn write_within<S>(
    stream: &mut S,
    response: Response,
    head_only: bool,
    step: Duration,
) -> std::io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    write_step(stream, &head_bytes(&response), step).await?;
    if !head_only {
        match response.body {
            Body::None => {}
            Body::Bytes(bytes) => write_step(stream, &bytes, step).await?,
            Body::Fixed(bytes) => write_step(stream, bytes, step).await?,
            Body::File { mut file, len } => {
                let mut left = len;
                let mut buf = vec![0u8; 64 * 1024];
                while left > 0 {
                    let want = left.min(buf.len() as u64) as usize;
                    let got = file.read(&mut buf[..want])?;
                    if got == 0 {
                        // The file shrank under us. The client sees a short body and drops it.
                        return Err(std::io::ErrorKind::UnexpectedEof.into());
                    }
                    write_step(stream, &buf[..got], step).await?;
                    left -= got as u64;
                }
            }
        }
    }
    stream.flush().await
}

async fn write_step<S>(stream: &mut S, bytes: &[u8], step: Duration) -> std::io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    for piece in bytes.chunks(64 * 1024) {
        match tokio::time::timeout(step, stream.write_all(piece)).await {
            Ok(done) => done?,
            Err(_) => return Err(std::io::ErrorKind::TimedOut.into()),
        }
    }
    Ok(())
}

/// The part of a file a `Range` header asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Span {
    /// No usable range: send the whole file.
    Whole,
    /// Bytes `start` to `end`, both included.
    Part { start: u64, end: u64 },
    /// A range that lies outside the file.
    Outside,
}

/// Read `Range: bytes=a-b`, `bytes=a-` or `bytes=-n` for a file of `len` bytes. Several ranges
/// at once are not supported and mean the whole file, which the standard allows.
pub(crate) fn span(range: Option<&str>, len: u64) -> Span {
    let Some(spec) = range.and_then(|r| r.trim().strip_prefix("bytes=")) else {
        return Span::Whole;
    };
    let Some((first, last)) = spec.split_once('-') else {
        return Span::Whole;
    };
    let number = |s: &str| {
        (!s.is_empty() && s.len() <= 18 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    match (number(first.trim()), number(last.trim())) {
        (Some(start), _) if start >= len => Span::Outside,
        (Some(start), Some(end)) if end >= start => Span::Part {
            start,
            end: end.min(len - 1),
        },
        (Some(start), None) if last.trim().is_empty() => Span::Part {
            start,
            end: len - 1,
        },
        (None, Some(n)) if first.trim().is_empty() && n > 0 && len > 0 => Span::Part {
            start: len.saturating_sub(n),
            end: len - 1,
        },
        (None, Some(_)) if first.trim().is_empty() => Span::Outside,
        _ => Span::Whole,
    }
}

/// A file as a response: the whole of it or the part a `Range` asks for, or "not modified"
/// when the browser already has the copy that `etag` names.
pub(crate) fn file_response(
    path: &std::path::Path,
    content_type: &'static str,
    cache: &'static str,
    etag: Option<String>,
    request: &Request,
) -> Response {
    let opened = std::fs::File::open(path).and_then(|f| f.metadata().map(|m| (f, m)));
    let Ok((mut file, meta)) = opened else {
        return Response::plain(404, "There is no such file.");
    };
    if !meta.is_file() {
        return Response::plain(404, "There is no such file.");
    }
    let len = meta.len();
    let mut response = Response {
        status: 200,
        content_type,
        cache,
        extra: vec![("Accept-Ranges", "bytes".to_string())],
        body: Body::None,
    };
    if let Some(etag) = etag {
        let same = request.header("if-none-match") == Some(etag.as_str());
        response.extra.push(("ETag", etag));
        if same {
            response.status = 304;
            return response;
        }
    }
    match span(request.header("range"), len) {
        Span::Whole => response.body = Body::File { file, len },
        Span::Part { start, end } => {
            if file.seek(SeekFrom::Start(start)).is_err() {
                return Response::plain(500, "The file could not be read.");
            }
            response.status = 206;
            response
                .extra
                .push(("Content-Range", format!("bytes {start}-{end}/{len}")));
            response.body = Body::File {
                file,
                len: end - start + 1,
            };
        }
        Span::Outside => {
            response.status = 416;
            response
                .extra
                .push(("Content-Range", format!("bytes */{len}")));
        }
    }
    response
}

/// The Content-Type for a file from an app's own folder: sound, pictures and video by their
/// names, everything else as plain bytes. Nothing a mini app keeps in its folder is served as
/// a script, a style sheet or a page, whatever the file is called.
pub(crate) fn media_type(file_name: &str) -> &'static str {
    let kind = content_type(file_name);
    let media = ["audio/", "video/", "image/"]
        .iter()
        .any(|family| kind.starts_with(family));
    match media {
        true => kind,
        false => "application/octet-stream",
    }
}

/// The Content-Type for a file name in the vendor cache. Nothing from disk is ever served as
/// HTML or SVG: the shell is the only page, and it is built in.
pub(crate) fn content_type(file_name: &str) -> &'static str {
    match crate::names::file_type(file_name).as_str() {
        "js" | "mjs" | "cjs" => JS,
        "wasm" => "application/wasm",
        "json" | "map" => JSON,
        "css" => "text/css; charset=utf-8",
        "txt" | "md" | "ts" => TEXT,
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "weba" => "audio/webm",
        "webm" => "video/webm",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        // .task, .tflite, .binarypb and everything unknown.
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read(bytes: &[u8]) -> Result<Request, ReadError> {
        let (mut client, mut server) = tokio::io::duplex(256 * 1024);
        client.write_all(bytes).await.unwrap();
        client.shutdown().await.unwrap();
        read_request(&mut server).await
    }

    fn status(result: Result<Request, ReadError>) -> u16 {
        match result {
            Err(ReadError::Refused(r)) => r.status,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_plain_request_is_read() {
        let req = read(b"GET /a/focus-guard/?k=abc&x=1 HTTP/1.1\r\nHost: 127.0.0.1:47800\r\nX-OpenDive-Key:  abc \r\n\r\n")
            .await
            .unwrap();
        assert_eq!(req.method, Method::Get);
        assert_eq!(req.path, "/a/focus-guard/");
        assert_eq!(req.query, "k=abc&x=1");
        assert_eq!(req.query_value("k"), Some("abc"));
        assert_eq!(req.query_value("y"), None);
        assert_eq!(req.header("host"), Some("127.0.0.1:47800"));
        assert_eq!(req.header("x-opendive-key"), Some("abc"));
        assert!(req.body.is_empty());
    }

    #[tokio::test]
    async fn a_post_body_is_read_to_its_length_and_no_further() {
        let req =
            read(b"POST /od/api/log HTTP/1.1\r\nHost: h\r\nContent-Length: 5\r\n\r\nhelloEXTRA")
                .await
                .unwrap();
        assert_eq!(req.method, Method::Post);
        assert_eq!(req.body, b"hello");
    }

    #[tokio::test]
    async fn requests_outside_the_limits_get_a_status() {
        assert_eq!(status(read(b"GET / HTTP/2.0\r\n\r\n").await), 505);
        assert_eq!(status(read(b"DELETE / HTTP/1.1\r\n\r\n").await), 405);
        assert_eq!(status(read(b"OPTIONS / HTTP/1.1\r\n\r\n").await), 405);
        assert_eq!(
            status(read(b"GET http://evil.example/ HTTP/1.1\r\n\r\n").await),
            400
        );
        assert_eq!(status(read(b"GET  / HTTP/1.1\r\n\r\n").await), 400);
        assert_eq!(status(read(b"GET /a\tb HTTP/1.1\r\n\r\n").await), 400);
        assert_eq!(
            status(read(b"GET / HTTP/1.1\r\nBad Header: x\r\n\r\n").await),
            400
        );
        assert_eq!(
            status(read(b"GET / HTTP/1.1\r\nA: b\r\n folded\r\n\r\n").await),
            400
        );
        assert_eq!(
            status(read(b"GET / HTTP/1.1\r\nA: b\nInjected: c\r\n\r\n").await),
            400
        );
        assert_eq!(
            status(read(b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n").await),
            400
        );
        assert_eq!(status(read(b"GET /\xff HTTP/1.1\r\n\r\n").await), 400);
        assert_eq!(
            status(read(b"GET / HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc").await),
            400
        );
        assert_eq!(status(read(b"POST / HTTP/1.1\r\n\r\n").await), 411);
        assert_eq!(
            status(read(b"POST / HTTP/1.1\r\nContent-Length: -1\r\n\r\n").await),
            400
        );
        assert_eq!(
            status(
                read(b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab").await
            ),
            400
        );
        assert_eq!(
            status(read(b"POST / HTTP/1.1\r\nContent-Length: 65537\r\n\r\n").await),
            413
        );
        assert_eq!(
            status(read(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").await),
            501
        );
        let long = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(TARGET_MAX));
        assert_eq!(status(read(long.as_bytes()).await), 414);
        let many: String = (0..=HEADERS_MAX).map(|i| format!("H{i}: v\r\n")).collect();
        assert_eq!(
            status(read(format!("GET / HTTP/1.1\r\n{many}\r\n").as_bytes()).await),
            431
        );
        let big = format!("GET / HTTP/1.1\r\nA: {}\r\n\r\n", "v".repeat(HEAD_MAX));
        assert_eq!(status(read(big.as_bytes()).await), 431);
    }

    #[tokio::test]
    async fn a_client_that_leaves_early_is_not_answered() {
        assert_eq!(read(b"").await.unwrap_err(), ReadError::Closed);
        assert_eq!(
            read(b"GET / HTTP/1.1\r\nHost").await.unwrap_err(),
            ReadError::Closed
        );
        assert_eq!(
            read(b"POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\nabc")
                .await
                .unwrap_err(),
            ReadError::Closed
        );
    }

    #[tokio::test]
    async fn every_response_carries_the_safety_headers() {
        let head = String::from_utf8(head_bytes(&Response::plain(404, "No."))).unwrap();
        assert!(head.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(head.contains(&format!(
            "Content-Security-Policy: {CONTENT_SECURITY_POLICY}\r\n"
        )));
        assert!(head.contains("X-Content-Type-Options: nosniff\r\n"));
        assert!(head.contains("Cross-Origin-Resource-Policy: same-origin\r\n"));
        assert!(head.contains("Connection: close\r\n"));
        assert!(head.contains("Content-Length: 4\r\n"));
        assert!(!head.to_ascii_lowercase().contains("access-control"));
        assert!(head.ends_with("\r\n\r\n"));
    }

    #[test]
    fn a_header_value_with_a_line_break_is_dropped() {
        let response =
            Response::plain(200, "x").with("Location", "/a\r\nSet-Cookie: x".to_string());
        let head = String::from_utf8(head_bytes(&response)).unwrap();
        assert!(!head.contains("Set-Cookie"));
        assert!(!head.contains("Location"));
    }

    #[test]
    fn the_policy_is_the_one_in_the_contract() {
        assert_eq!(
            CONTENT_SECURITY_POLICY,
            "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' blob:; worker-src 'self' blob:; \
             connect-src 'self'; img-src 'self' data: blob:; media-src 'self' data: blob:; \
             style-src 'self' 'unsafe-inline'; font-src 'self'; frame-ancestors 'none'; \
             base-uri 'none'; form-action 'none'"
        );
    }

    #[test]
    fn ranges_are_read_the_way_browsers_send_them() {
        assert_eq!(span(None, 100), Span::Whole);
        assert_eq!(
            span(Some("bytes=0-1"), 100),
            Span::Part { start: 0, end: 1 }
        );
        assert_eq!(
            span(Some("bytes=10-"), 100),
            Span::Part { start: 10, end: 99 }
        );
        assert_eq!(
            span(Some("bytes=-10"), 100),
            Span::Part { start: 90, end: 99 }
        );
        assert_eq!(
            span(Some("bytes=-500"), 100),
            Span::Part { start: 0, end: 99 }
        );
        assert_eq!(
            span(Some("bytes=50-5000"), 100),
            Span::Part { start: 50, end: 99 }
        );
        assert_eq!(span(Some("bytes=100-"), 100), Span::Outside);
        assert_eq!(span(Some("bytes=-0"), 100), Span::Outside);
        assert_eq!(span(Some("bytes=0-"), 0), Span::Outside);
        assert_eq!(span(Some("bytes=5-2"), 100), Span::Whole);
        assert_eq!(span(Some("bytes=0-1,5-6"), 100), Span::Whole);
        assert_eq!(span(Some("lines=0-1"), 100), Span::Whole);
        assert_eq!(span(Some("bytes=a-b"), 100), Span::Whole);
    }

    #[test]
    fn content_types_are_the_ones_browsers_need() {
        assert_eq!(
            content_type("vision_bundle.mjs"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            content_type("vision_wasm_internal.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            content_type("vision_wasm_internal.wasm"),
            "application/wasm"
        );
        assert_eq!(
            content_type("face_landmarker.task"),
            "application/octet-stream"
        );
        assert_eq!(content_type("model.tflite"), "application/octet-stream");
        assert_eq!(content_type("graph.binarypb"), "application/octet-stream");
        assert_eq!(content_type("clip.MP3"), "audio/mpeg");
        assert_eq!(content_type("clip.wav"), "audio/wav");
        assert_eq!(content_type("clip.ogg"), "audio/ogg");
        assert_eq!(content_type("clip.m4a"), "audio/mp4");
        // Nothing from disk becomes a page.
        assert_eq!(content_type("page.html"), "application/octet-stream");
        assert_eq!(content_type("drawing.svg"), "application/octet-stream");
        assert_eq!(content_type("noext"), "application/octet-stream");
    }

    #[test]
    fn an_apps_own_files_are_sound_pictures_video_or_plain_bytes() {
        assert_eq!(media_type("clip.mp3"), "audio/mpeg");
        assert_eq!(media_type("clip.WAV"), "audio/wav");
        assert_eq!(media_type("face.png"), "image/png");
        assert_eq!(media_type("walk.mp4"), "video/mp4");
        for name in [
            "x.js", "x.mjs", "x.cjs", "x.wasm", "x.json", "x.css", "x.txt", "x.html", "x.svg",
            "x.xhtml", "x.xml", "x.pdf", "x",
        ] {
            assert_eq!(media_type(name), "application/octet-stream", "{name}");
        }
    }

    #[test]
    fn the_time_to_send_grows_with_the_size_and_is_bounded() {
        let pace = Pace {
            step: Duration::from_secs(30),
            rate: 1024 * 1024,
        };
        assert_eq!(pace.budget(0), Duration::from_secs(30));
        assert_eq!(pace.budget(16 * 1024 * 1024), Duration::from_secs(46));
        let never_zero = Pace {
            step: Duration::from_secs(1),
            rate: 0,
        };
        assert!(never_zero.budget(u64::MAX) > Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_reader_that_takes_nothing_is_given_up_on() {
        // A pipe that holds 1 KiB and is never read: the body cannot go through.
        let (mut near, _far) = tokio::io::duplex(1024);
        let response = Response {
            status: 200,
            content_type: TEXT,
            cache: NO_STORE,
            extra: Vec::new(),
            body: Body::Bytes(vec![b'a'; 64 * 1024]),
        };
        let pace = Pace {
            step: Duration::from_millis(100),
            rate: 1024 * 1024,
        };
        let started = std::time::Instant::now();
        let sent = write_response(&mut near, response, false, pace).await;
        assert_eq!(sent.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
