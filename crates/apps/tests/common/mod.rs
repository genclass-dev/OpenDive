// Helpers for the tests: scratch folders, a free port, a raw HTTP client that sends exactly
// the bytes it is given, and a small fake of the package host.
// Invariants: everything stays on 127.0.0.1; nothing here touches the internet, a camera, a
// microphone or a browser.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A folder of its own for one test, empty and not yet created.
pub fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "opendive-apps-{}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// A port nothing listens on right now.
pub fn free_port() -> u16 {
    let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
    probe.local_addr().expect("its address").port()
}

/// An HTTP answer, taken apart.
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

/// Send these exact bytes to the server on `port` and read its answer to the end. Nothing is
/// tidied on the way, so a path with dots in it arrives as written.
pub async fn send(port: u16, request: &[u8]) -> Reply {
    send_within(port, request, Duration::from_secs(20)).await
}

/// `send`, waiting up to `limit` for the whole answer.
pub async fn send_within(port: u16, request: &[u8], limit: Duration) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("the server takes the connection");
    // The server may answer and close before everything is sent; that is not an error here.
    let _ = stream.write_all(request).await;
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(limit, stream.read_to_end(&mut raw)).await;
    parse(&raw)
}

/// GET `target` the way a browser on this computer would name the server.
pub async fn get(port: u16, target: &str) -> Reply {
    let request = format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    send(port, request.as_bytes()).await
}

/// A request with extra header lines (each "Name: value") and an optional body.
pub async fn call(
    port: u16,
    method: &str,
    target: &str,
    headers: &[String],
    body: Option<&[u8]>,
) -> Reply {
    let mut request = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    for header in headers {
        request.push_str(header);
        request.push_str("\r\n");
    }
    if let Some(body) = body {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    let mut bytes = request.into_bytes();
    bytes.extend_from_slice(body.unwrap_or_default());
    send(port, &bytes).await
}

fn parse(raw: &[u8]) -> Reply {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let body = raw.get(split + 4..).unwrap_or_default().to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

/// What the fake host answers for one path.
#[derive(Clone)]
enum Canned {
    /// A status and a body, with its length announced.
    Sized(u16, Vec<u8>),
    /// A body without a Content-Length: it ends when the connection closes.
    Unsized(Vec<u8>),
    /// A promised length, then fewer bytes and a closed connection.
    Short(usize, Vec<u8>),
    /// A 302 that points somewhere else.
    Redirect(String),
}

/// A stand-in for the package host and the model host, on a local port. It records every
/// path it is asked for.
pub struct Upstream {
    port: u16,
    answers: Arc<Mutex<HashMap<String, Canned>>>,
    asked: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Upstream {
    pub async fn start() -> Upstream {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("a port");
        let port = listener.local_addr().expect("its address").port();
        let answers: Arc<Mutex<HashMap<String, Canned>>> = Arc::default();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let (table, log) = (answers.clone(), asked.clone());
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(reply_once(stream, table.clone(), log.clone()));
            }
        });
        Upstream {
            port,
            answers,
            asked,
            task,
        }
    }

    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn put(&self, path: &str, status: u16, body: &[u8]) {
        self.set(path, Canned::Sized(status, body.to_vec()));
    }

    pub fn put_unsized(&self, path: &str, body: &[u8]) {
        self.set(path, Canned::Unsized(body.to_vec()));
    }

    pub fn put_short(&self, path: &str, promised: usize, body: &[u8]) {
        self.set(path, Canned::Short(promised, body.to_vec()));
    }

    /// Answer `path` with a redirect to `location`.
    pub fn put_redirect(&self, path: &str, location: &str) {
        self.set(path, Canned::Redirect(location.to_string()));
    }

    fn set(&self, path: &str, canned: Canned) {
        self.answers
            .lock()
            .expect("the table")
            .insert(path.to_string(), canned);
    }

    /// How many requests arrived.
    pub fn hits(&self) -> usize {
        self.asked.lock().expect("the log").len()
    }

    /// The paths asked for, in order.
    pub fn paths(&self) -> Vec<String> {
        self.asked.lock().expect("the log").clone()
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn reply_once(
    mut stream: TcpStream,
    answers: Arc<Mutex<HashMap<String, Canned>>>,
    asked: Arc<Mutex<Vec<String>>>,
) {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 2048];
    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&raw).to_string();
    let path = head.split(' ').nth(1).unwrap_or("").to_string();
    asked.lock().expect("the log").push(path.clone());
    let canned = answers.lock().expect("the table").get(&path).cloned();
    let bytes = match canned {
        Some(Canned::Sized(status, body)) => {
            let mut out = format!(
                "HTTP/1.1 {status} Canned\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            out.extend_from_slice(&body);
            out
        }
        Some(Canned::Unsized(body)) => {
            let mut out = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
            out.extend_from_slice(&body);
            out
        }
        Some(Canned::Short(promised, body)) => {
            let mut out = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {promised}\r\nConnection: close\r\n\r\n"
            )
            .into_bytes();
            out.extend_from_slice(&body);
            out
        }
        Some(Canned::Redirect(location)) => format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes(),
        None => {
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        }
    };
    let _ = stream.write_all(&bytes).await;
    let _ = stream.shutdown().await;
}
