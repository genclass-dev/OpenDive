// The mini app server: listens on this computer only and serves the page, the scripts, the
// apps and the vendor cache (see `routes` for what is answered and `http` for how).
// Invariants: the listener is bound to 127.0.0.1 and never to another address; the server's
// key is fresh random bytes from the operating system for every start and is written only to
// `.server.json` in the apps folder, readable only by the user, and removed on stop; a page
// is given a key of its own app (`keys`), never the server's; one request per connection,
// read within a time limit; a connection that has not sent its request can be made to give
// its place to a newer one, so idle connections never keep a real request out; at most a
// fixed number of requests are answered at once and at most a fixed number wait; a connection
// that misbehaves ends by itself and never takes the server down; `running` trusts
// `.server.json` only after the server it names has proved that it holds the key, and it
// never sends that key anywhere.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::http::{read_request, write_response, Method, Pace, ReadError, Response};
use crate::keys::{looks_like_key, new_key, page_key, proof, same_bytes};
use crate::routes::{answer, Runs, Shared};
use crate::store::{make_dir, read_capped, write_atomic, Apps};
use crate::vendor::{Cache, Source};

/// The first port tried when none is asked for.
pub const FIRST_PORT: u16 = 47800;
/// The last port tried when none is asked for.
pub const LAST_PORT: u16 = 47820;
/// The file in the apps folder that says where a running server is.
const INFO_FILE: &str = ".server.json";
/// Events kept for a listener that falls behind.
const EVENTS_KEPT: usize = 256;
/// After an answer, what the client is still sending is taken for this long, so the answer is
/// not lost to a connection reset.
const LINGER: Duration = Duration::from_millis(500);
const LINGER_BYTES: usize = 1024 * 1024;
/// How many connections over the limit get a "try again" at the same time.
const SPARE_ANSWERS: usize = 16;
/// How long `running` waits for the whole answer of the server it asks.
const PING_TIME: Duration = Duration::from_millis(1200);

/// Carries out a task on the computer for a mini app that called `od.run`. The server calls
/// this only for an app the user allowed, one task at a time.
#[async_trait]
pub trait Runner: Send + Sync {
    /// Carry out `task` for the app called `app`. Ok is a short summary of what was done, Err
    /// says in plain words why it was not. The future is dropped when a run takes too long.
    async fn run(&self, app: &str, task: &str) -> Result<String, String>;
}

/// How to serve.
#[derive(Clone, Default)]
pub struct ServeOpts {
    /// The port to listen on. 0: 47800, or the next free one up to 47820.
    pub port: u16,
    /// Where fetched package files and models are kept. Empty: `.cache` in the apps folder.
    pub cache_dir: PathBuf,
    /// What carries out `od.run` tasks. None: every such request is refused.
    pub runner: Option<Arc<dyn Runner>>,
    /// Serve package files and models only from the cache, and fetch nothing.
    pub offline: bool,
}

/// What a mini app page reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppEvent {
    /// The page changed state: "loaded", "running", "stopped" or "error".
    State {
        app: String,
        state: String,
        detail: String,
    },
    /// Something the app did or said: a sound it played, a line it logged, an error.
    Log {
        app: String,
        level: String,
        text: String,
    },
}

/// A server that another process (or this one) started and that still answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    pub port: u16,
    /// The server's own key. Keep it out of logs and out of pages; `url_for` makes the key a
    /// page gets from it.
    pub key: String,
    pub pid: u32,
}

/// The limits a server runs with. `Server::start` uses `Tuning::default()`; only this crate's
/// tests use others, to keep them fast and off the internet.
pub(crate) struct Tuning {
    /// How long a client has to send its whole request.
    pub read_time: Duration,
    /// How long one write may make no progress.
    pub write_step: Duration,
    /// The slowest a reader may take an answer on average, in bytes a second.
    pub write_rate: u64,
    /// The pause between two runs of the same app.
    pub run_gap: Duration,
    /// The longest one run may take.
    pub run_time: Duration,
    /// Requests answered at once.
    pub connections: usize,
    /// Connections that have not sent their request yet, or wait for a free answer.
    pub waiting: usize,
    /// How long a request waits for a free answer before it is told to try again.
    pub answer_wait: Duration,
    /// Where the vendor cache fetches from.
    pub source: Source,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            read_time: Duration::from_secs(10),
            write_step: Duration::from_secs(30),
            write_rate: 1024 * 1024,
            run_gap: Duration::from_secs(5),
            run_time: Duration::from_secs(600),
            connections: 64,
            waiting: 256,
            answer_wait: Duration::from_secs(3),
            source: Source::default(),
        }
    }
}

/// A running server. Stop it with `stop`; dropping it stops it too.
pub struct Server {
    port: u16,
    key: String,
    events: broadcast::Sender<AppEvent>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
    info: PathBuf,
    heard: Arc<parking_lot::Mutex<Instant>>,
}

impl Server {
    /// Start serving the apps in `apps`. Fails when the port is taken, or when a server for
    /// the same apps folder is already running (use `running` to find it).
    pub async fn start(apps: Apps, opts: ServeOpts) -> Result<Server, String> {
        Server::start_tuned(apps, opts, Tuning::default()).await
    }

    pub(crate) async fn start_tuned(
        apps: Apps,
        opts: ServeOpts,
        tuning: Tuning,
    ) -> Result<Server, String> {
        make_dir(apps.dir())?;
        let dir = apps.dir().to_path_buf();
        // Asked from a thread of its own: the check waits on a socket.
        let other = tokio::task::spawn_blocking(move || running(&dir))
            .await
            .ok()
            .flatten();
        if let Some(other) = other {
            return Err(format!(
                "A mini app server is already running for this folder, on port {}.",
                other.port
            ));
        }

        let listener = bind(opts.port).await?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("The server could not start: {e}"))?
            .port();
        let key = new_key()?;
        let cache_dir = if opts.cache_dir.as_os_str().is_empty() {
            apps.dir().join(".cache")
        } else {
            opts.cache_dir
        };
        let (events, _) = broadcast::channel(EVENTS_KEPT);
        let info = apps.dir().join(INFO_FILE);
        let heard = Arc::new(parking_lot::Mutex::new(Instant::now()));
        let shared = Arc::new(Shared {
            heard: heard.clone(),
            apps,
            port,
            key: key.clone(),
            cache: Cache::new(cache_dir, tuning.source, opts.offline),
            runner: opts.runner,
            events: events.clone(),
            runs: Runs::new(tuning.run_gap, tuning.run_time),
        });
        let here = Running {
            port,
            key: key.clone(),
            pid: std::process::id(),
        };
        let text = serde_json::to_string(&here).unwrap_or_default();
        write_atomic(&info, text.as_bytes())?;

        let cancel = CancellationToken::new();
        let limits = Limits {
            read_time: tuning.read_time,
            pace: Pace {
                step: tuning.write_step,
                rate: tuning.write_rate,
            },
            answer_wait: tuning.answer_wait,
            lobby: Lobby::new(tuning.waiting),
            slots: Arc::new(Semaphore::new(tuning.connections)),
            spare: Arc::new(Semaphore::new(SPARE_ANSWERS)),
        };
        let task = tokio::spawn(accept(listener, shared, limits, cancel.clone()));
        Ok(Server {
            port,
            key,
            events,
            cancel,
            task: Some(task),
            info,
            heard,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The server's own key: it opens /od/api/ for every app. It is for the host only. Keep
    /// it out of logs and never put it into a page's address; `url_of` gives a page the key
    /// of its own app.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The key the page of the app called `name` sends with its /od/api/ requests. It opens
    /// the API for that app only. A mini app's code can read it, which is why it is not the
    /// server's key.
    pub fn key_of(&self, name: &str) -> String {
        page_key(&self.key, name)
    }

    /// The address that opens an app's page, with that app's key in it.
    pub fn url_of(&self, name: &str) -> String {
        page_url(self.port, &self.key, name)
    }

    /// How long it has been since a page last spoke to the server (since the start, when
    /// none has). An open page asks about its app once a minute, so a long quiet means no
    /// page is open.
    pub fn quiet_for(&self) -> Duration {
        self.heard.lock().elapsed()
    }

    /// What mini app pages report from now on: state changes and log lines.
    pub fn events(&self) -> broadcast::Receiver<AppEvent> {
        self.events.subscribe()
    }

    /// Stop listening, end open connections and remove `.server.json`.
    pub async fn stop(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        forget(&self.info, self.port, &self.key);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.cancel.cancel();
        forget(&self.info, self.port, &self.key);
    }
}

/// The server for this apps folder, when one is running and proves that it holds the key in
/// `.server.json`. The key itself is not sent, so a program that took over a dead server's
/// port learns nothing and is not mistaken for it. Waits on a socket for up to about a second
/// and a half in the worst case; from async code call it with `spawn_blocking`.
pub fn running(apps_dir: &Path) -> Option<Running> {
    let found = read_info(&apps_dir.join(INFO_FILE))?;
    answers(&found).then_some(found)
}

/// The address that opens an app's page on a server found with `running`, with that app's
/// key in it.
pub fn url_for(running: &Running, name: &str) -> String {
    page_url(running.port, &running.key, name)
}

/// The page's address. The key in it is the app's own, made from the server's key.
fn page_url(port: u16, server_key: &str, name: &str) -> String {
    let key = page_key(server_key, name);
    format!("http://127.0.0.1:{port}/a/{name}/?k={key}")
}

async fn bind(port: u16) -> Result<TcpListener, String> {
    if port != 0 {
        return TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|e| format!("Port {port} cannot be used: {e}"));
    }
    for port in FIRST_PORT..=LAST_PORT {
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return Ok(listener);
        }
    }
    Err(format!(
        "No port between {FIRST_PORT} and {LAST_PORT} is free."
    ))
}

fn read_info(path: &Path) -> Option<Running> {
    let text = read_capped(path, 4096)?;
    let found: Running = serde_json::from_slice(&text).ok()?;
    (found.port != 0 && looks_like_key(&found.key)).then_some(found)
}

/// Remove `.server.json`, but only when it still describes this server.
fn forget(path: &Path, port: u16, key: &str) {
    if read_info(path).is_some_and(|found| found.port == port && found.key == key) {
        let _ = std::fs::remove_file(path);
    }
}

/// Ask the server in `.server.json` whether it is there: it must say it is the process the
/// file names and prove, for a number made up just now, that it holds the file's key. The key
/// is not sent. Whatever listens on the port gets `PING_TIME` for its whole answer.
fn answers(found: &Running) -> bool {
    use std::io::{Read, Write};
    let Ok(nonce) = new_key() else {
        return false;
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, found.port));
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(400))
    else {
        return false;
    };
    let until = std::time::Instant::now() + PING_TIME;
    if stream.set_write_timeout(Some(PING_TIME)).is_err() {
        return false;
    }
    let request = format!(
        "GET /od/api/ping?n={nonce} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        found.port
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut reply = Vec::new();
    let mut chunk = [0u8; 2048];
    while reply.len() < 8192 {
        // The time left for the whole answer, so one byte now and then cannot stretch it.
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return false;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => reply.extend_from_slice(&chunk[..n]),
        }
    }
    let reply = String::from_utf8_lossy(&reply);
    let Some((head, body)) = reply.split_once("\r\n\r\n") else {
        return false;
    };
    let Ok(said) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let proved = said["proof"]
        .as_str()
        .is_some_and(|p| same_bytes(p.as_bytes(), proof(&found.key, &nonce).as_bytes()));
    head.starts_with("HTTP/1.1 200 ") && said["ok"] == true && said["pid"] == found.pid && proved
}

/// The connections that have no answer slot yet: those still sending their request, oldest
/// first, and those whose request is read and waits for a free answer. It holds at most `max`.
/// When it is full, the connection that has gone longest without sending a whole request
/// gives its seat to the newcomer. A real request arrives within a moment of its connection,
/// so the ones that lose their seat are the ones that only sit there.
struct Lobby {
    max: usize,
    inner: parking_lot::Mutex<LobbyInner>,
}

#[derive(Default)]
struct LobbyInner {
    next: u64,
    /// Seats whose request has not arrived, oldest first, each with the way to end it.
    reading: VecDeque<(u64, CancellationToken)>,
    /// Seats whose request is read and that wait for a free answer.
    waiting: usize,
}

impl Lobby {
    fn new(max: usize) -> Arc<Lobby> {
        Arc::new(Lobby {
            max: max.max(1),
            inner: parking_lot::Mutex::new(LobbyInner::default()),
        })
    }

    /// A seat for a new connection. None when every seat is held by a request that was read
    /// and waits for its answer: then there is nobody to send away.
    fn enter(self: &Arc<Lobby>) -> Option<Seat> {
        let mut inner = self.inner.lock();
        if inner.reading.len() + inner.waiting >= self.max {
            let (_, oldest) = inner.reading.pop_front()?;
            oldest.cancel();
        }
        let id = inner.next;
        inner.next += 1;
        let given_away = CancellationToken::new();
        inner.reading.push_back((id, given_away.clone()));
        Some(Seat {
            lobby: self.clone(),
            id,
            given_away,
            read: false,
        })
    }
}

/// One connection's place in the lobby. Dropping it frees the place.
struct Seat {
    lobby: Arc<Lobby>,
    id: u64,
    /// Cancelled when the seat went to a newer connection.
    given_away: CancellationToken,
    /// Whether the request has been read.
    read: bool,
}

impl Seat {
    /// The whole request has arrived, so the seat can no longer be given away. False when it
    /// already was.
    fn request_read(&mut self) -> bool {
        let mut inner = self.lobby.inner.lock();
        let Some(at) = inner.reading.iter().position(|(id, _)| *id == self.id) else {
            return false;
        };
        inner.reading.remove(at);
        inner.waiting += 1;
        self.read = true;
        true
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut inner = self.lobby.inner.lock();
        if self.read {
            inner.waiting = inner.waiting.saturating_sub(1);
        } else if let Some(at) = inner.reading.iter().position(|(id, _)| *id == self.id) {
            inner.reading.remove(at);
        }
    }
}

#[derive(Clone)]
struct Limits {
    read_time: Duration,
    pace: Pace,
    answer_wait: Duration,
    /// The connections that have no answer slot yet.
    lobby: Arc<Lobby>,
    /// One per request being answered.
    slots: Arc<Semaphore>,
    /// One per connection that is being told the server is full.
    spare: Arc<Semaphore>,
}

async fn accept(
    listener: TcpListener,
    shared: Arc<Shared>,
    limits: Limits,
    cancel: CancellationToken,
) {
    loop {
        let accepted = tokio::select! {
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => accepted,
        };
        let Ok((mut stream, peer)) = accepted else {
            // Out of file handles, most likely. Give the others time to finish.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let Some(seat) = limits.lobby.enter() else {
            // Every seat is held by a request that waits for its answer. A few of the extra
            // connections are told so; beyond that they are just closed.
            if let Ok(spare) = limits.spare.clone().try_acquire_owned() {
                let pace = limits.pace;
                tokio::spawn(async move {
                    let busy = Response::plain(503, "Too many connections. Try again in a moment.");
                    finish(&mut stream, busy, false, pace).await;
                    drop(spare);
                });
            }
            continue;
        };
        let shared = shared.clone();
        let limits = limits.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = serve(stream, &shared, &limits, seat) => {}
            }
        });
    }
}

/// One connection: one request, one answer.
async fn serve(mut stream: TcpStream, shared: &Shared, limits: &Limits, mut seat: Seat) {
    let _ = stream.set_nodelay(true);
    let pace = limits.pace;
    let read = tokio::select! {
        // The seat went to a newer connection: this one said nothing for too long. It is
        // closed without an answer, the same as a client that left.
        _ = seat.given_away.cancelled() => return,
        read = tokio::time::timeout(limits.read_time, read_request(&mut stream)) => read,
    };
    let request = match read {
        Ok(Ok(request)) => request,
        Ok(Err(ReadError::Closed)) => return,
        Ok(Err(ReadError::Refused(refusal))) => {
            return finish(&mut stream, Response::refusal(refusal), false, pace).await;
        }
        Err(_) => {
            let late = Response::plain(408, "The request took too long to arrive.");
            return finish(&mut stream, late, false, pace).await;
        }
    };
    if !seat.request_read() {
        return;
    }
    let waited = tokio::time::timeout(limits.answer_wait, limits.slots.acquire()).await;
    let Ok(Ok(slot)) = waited else {
        let busy = Response::plain(503, "Too many requests at once. Try again in a moment.");
        return finish(&mut stream, busy, false, pace).await;
    };
    drop(seat);
    let response = answer(shared, &request).await;
    finish(&mut stream, response, request.method == Method::Head, pace).await;
    drop(slot);
}

/// Send the answer and close: first our side, then wait briefly for the client's, taking
/// whatever it is still sending.
async fn finish(stream: &mut TcpStream, response: Response, head_only: bool, pace: Pace) {
    if write_response(stream, response, head_only, pace)
        .await
        .is_err()
    {
        return;
    }
    let _ = stream.shutdown().await;
    let drain = async {
        let mut sink = [0u8; 4096];
        let mut left = LINGER_BYTES;
        while left > 0 {
            match stream.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(n) => left = left.saturating_sub(n),
            }
        }
    };
    let _ = tokio::time::timeout(LINGER, drain).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Made;
    use crate::testing::{free_port, get, scratch, send, Upstream};
    use crate::vendor::Pins;

    fn app(apps: &Apps, name: &str) {
        let made = Made {
            name: name.to_string(),
            about: "A test app".to_string(),
            needs: vec!["camera".to_string()],
            code: format!(
                "// name: {name}\n// about: A test app\n// needs: camera\nexport default async function (od) {{}}\n"
            ),
        };
        apps.save(&made, "a test").unwrap();
    }

    fn opts(cache_dir: PathBuf, offline: bool) -> ServeOpts {
        ServeOpts {
            port: free_port(),
            cache_dir,
            runner: None,
            offline,
        }
    }

    fn tuned(upstream: &Upstream, max_bytes: u64) -> Tuning {
        let table = format!(
            r#"{{ "packages": {{ "tasks-vision": {{ "npm": "@mediapipe/tasks-vision", "version": "1.4.0" }} }},
                 "models": {{ "face.task": "{}/m/face.task" }} }}"#,
            upstream.base()
        );
        Tuning {
            source: Source {
                pins: Arc::new(Pins::parse(&table, true).unwrap()),
                npm_base: format!("{}/npm", upstream.base()),
                allow_http: true,
                max_bytes,
            },
            ..Tuning::default()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_vendor_routes_fetch_once_then_serve_from_the_cache() {
        let upstream = Upstream::start().await;
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/vision_bundle.mjs",
            200,
            b"export const a = 1;",
        );
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.wasm",
            200,
            b"\0asm\x01\0\0\0",
        );
        upstream.put("/m/face.task", 200, &[5u8; 2000]);
        let dir = scratch("server-vendor");
        let apps = Apps::at(dir.join("apps"));
        let server =
            Server::start_tuned(apps, opts(dir.join("cache"), false), tuned(&upstream, 4096))
                .await
                .unwrap();
        let port = server.port();

        let bundle = get(port, "/od/vendor/tasks-vision/vision_bundle.mjs").await;
        assert_eq!(bundle.status, 200);
        assert_eq!(
            bundle.header("content-type"),
            Some("text/javascript; charset=utf-8")
        );
        assert_eq!(bundle.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(bundle.header("cache-control"), Some("no-cache"));
        assert_eq!(bundle.body, b"export const a = 1;");
        let etag = bundle.header("etag").unwrap().to_string();
        assert!(etag.starts_with("\"1.4.0-"));

        let wasm = get(port, "/od/vendor/tasks-vision/wasm/vision.wasm").await;
        assert_eq!(wasm.status, 200);
        assert_eq!(wasm.header("content-type"), Some("application/wasm"));

        let model = get(port, "/od/vendor/models/face.task").await;
        assert_eq!(model.status, 200);
        assert_eq!(
            model.header("content-type"),
            Some("application/octet-stream")
        );
        assert_eq!(model.body, vec![5u8; 2000]);
        assert_eq!(upstream.hits(), 3);

        // Again: from disk, and a browser that has the copy is told so.
        assert_eq!(
            get(port, "/od/vendor/tasks-vision/vision_bundle.mjs")
                .await
                .body,
            b"export const a = 1;"
        );
        let request = format!(
            "GET /od/vendor/tasks-vision/vision_bundle.mjs HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nIf-None-Match: {etag}\r\n\r\n"
        );
        let unchanged = send(port, request.as_bytes()).await;
        assert_eq!(unchanged.status, 304);
        assert!(unchanged.body.is_empty());
        let part = send(
            port,
            format!("GET /od/vendor/models/face.task HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nRange: bytes=10-19\r\n\r\n").as_bytes(),
        )
        .await;
        assert_eq!(part.status, 206);
        assert_eq!(part.header("content-range"), Some("bytes 10-19/2000"));
        assert_eq!(part.body, vec![5u8; 10]);
        assert_eq!(upstream.hits(), 3, "nothing was fetched a second time");

        // What is not pinned is not fetched, whatever the path looks like.
        for path in [
            "/od/vendor/left-pad/index.js",
            "/od/vendor/tasks-vision/",
            "/od/vendor/tasks-vision/../../etc/passwd",
            "/od/vendor/tasks-vision/%2e%2e/x.js",
            "/od/vendor/tasks-vision/.npmrc",
            "/od/vendor/models/other.task",
            "/od/vendor/models/../face.task",
        ] {
            assert_eq!(get(port, path).await.status, 404, "{path}");
        }
        assert_eq!(
            get(port, "/od/vendor/tasks-vision/missing.js").await.status,
            404
        );
        assert_eq!(upstream.hits(), 4, "only the plain, pinned path went out");
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_over_the_cap_is_a_502_and_offline_is_a_503() {
        let upstream = Upstream::start().await;
        upstream.put("/m/face.task", 200, &[5u8; 2000]);
        upstream.put("/npm/@mediapipe/tasks-vision@1.4.0/small.js", 200, b"ok");
        let dir = scratch("server-cap");
        let apps = Apps::at(dir.join("apps"));
        let server = Server::start_tuned(
            apps.clone(),
            opts(dir.join("cache"), false),
            tuned(&upstream, 1000),
        )
        .await
        .unwrap();
        assert_eq!(
            get(server.port(), "/od/vendor/models/face.task")
                .await
                .status,
            502
        );
        assert_eq!(
            get(server.port(), "/od/vendor/tasks-vision/small.js")
                .await
                .status,
            200
        );
        server.stop().await;

        let offline =
            Server::start_tuned(apps, opts(dir.join("cache"), true), tuned(&upstream, 4096))
                .await
                .unwrap();
        let hits = upstream.hits();
        assert_eq!(
            get(offline.port(), "/od/vendor/tasks-vision/small.js")
                .await
                .body,
            b"ok"
        );
        assert_eq!(
            get(offline.port(), "/od/vendor/models/face.task")
                .await
                .status,
            503
        );
        assert_eq!(upstream.hits(), hits, "offline fetched nothing");
        offline.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_client_is_cut_off_and_the_server_keeps_answering() {
        let dir = scratch("server-slow");
        let apps = Apps::at(dir.join("apps"));
        let tuning = Tuning {
            read_time: Duration::from_millis(200),
            ..Tuning::default()
        };
        let server = Server::start_tuned(apps, opts(dir.join("cache"), true), tuning)
            .await
            .unwrap();
        let port = server.port();
        // Half a request, then silence.
        let mut slow = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        slow.write_all(b"GET /od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1")
            .await
            .unwrap();
        let mut reply = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), slow.read_to_end(&mut reply))
            .await
            .expect("the server closes a slow connection")
            .unwrap();
        assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 408 "));
        assert_eq!(get(port, "/od/sdk.js").await.status, 200);
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app with one large file of zeros in its folder. The file takes no room on disk.
    fn app_with_a_large_file(apps: &Apps, name: &str, bytes: u64) {
        app(apps, name);
        let files = apps.dir().join(name).join("files");
        std::fs::create_dir_all(&files).unwrap();
        let file = std::fs::File::create(files.join("large.mp4")).unwrap();
        file.set_len(bytes).unwrap();
    }

    #[test]
    fn the_lobby_gives_the_oldest_silent_seat_to_a_newcomer() {
        let lobby = Lobby::new(3);
        let first = lobby.enter().unwrap();
        let mut second = lobby.enter().unwrap();
        let third = lobby.enter().unwrap();
        assert!(!first.given_away.is_cancelled());
        // Full: the one that has waited longest without a request makes room.
        let fourth = lobby.enter().unwrap();
        assert!(first.given_away.is_cancelled());
        assert!(!second.given_away.is_cancelled());
        // A seat whose request has arrived is not given away.
        assert!(second.request_read());
        let fifth = lobby.enter().unwrap();
        assert!(third.given_away.is_cancelled());
        assert!(!second.given_away.is_cancelled());
        // A seat that was given away cannot be kept by sending the request late.
        let mut late = first;
        assert!(!late.request_read());
        // When every seat holds a request that was read, there is nobody to send away.
        let (mut fourth, mut fifth) = (fourth, fifth);
        assert!(fourth.request_read() && fifth.request_read());
        assert!(lobby.enter().is_none());
        // A seat that is dropped is free again.
        drop(fifth);
        let sixth = lobby.enter().unwrap();
        assert!(!sixth.given_away.is_cancelled());
        drop((second, third, fourth, late, sixth));
        let inner = lobby.inner.lock();
        assert_eq!((inner.reading.len(), inner.waiting), (0, 0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_so_many_requests_are_answered_at_once() {
        let dir = scratch("server-full");
        let apps = Apps::at(dir.join("apps"));
        app_with_a_large_file(&apps, "big-app", 64 * 1024 * 1024);
        let tuning = Tuning {
            connections: 2,
            answer_wait: Duration::from_millis(300),
            write_step: Duration::from_secs(20),
            ..Tuning::default()
        };
        let server = Server::start_tuned(apps, opts(dir.join("cache"), true), tuning)
            .await
            .unwrap();
        let port = server.port();
        // Two clients ask for the large file and then take nothing, so both answers stall.
        let mut stalled = Vec::new();
        for _ in 0..2 {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let request = format!(
                "GET /a/big-app/files/large.mp4 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            stalled.push(stream);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = std::time::Instant::now();
        let full = get(port, "/od/sdk.js").await;
        assert_eq!(full.status, 503, "a third request is told to try again");
        assert!(
            started.elapsed() >= Duration::from_millis(250),
            "after a short wait"
        );
        drop(stalled);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(get(port, "/od/sdk.js").await.status, 200);
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn connections_that_say_nothing_cannot_keep_a_request_out() {
        let dir = scratch("server-idle");
        let apps = Apps::at(dir.join("apps"));
        let tuning = Tuning {
            connections: 2,
            waiting: 8,
            ..Tuning::default()
        };
        let server = Server::start_tuned(apps, opts(dir.join("cache"), true), tuning)
            .await
            .unwrap();
        let port = server.port();
        let mut idle = Vec::new();
        for i in 0..100 {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            if i % 2 == 0 {
                stream
                    .write_all(b"GET /od/sdk.js HTTP/1.1\r\nHost: 127.")
                    .await
                    .unwrap();
            }
            idle.push(stream);
        }
        let started = std::time::Instant::now();
        for _ in 0..5 {
            assert_eq!(get(port, "/od/sdk.js").await.status, 200);
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the request did not wait for the silent ones"
        );
        // The first silent connection lost its seat: it was closed without an answer.
        let mut gone = Vec::new();
        let closed =
            tokio::time::timeout(Duration::from_secs(2), idle[0].read_to_end(&mut gone)).await;
        assert!(closed.is_ok(), "the oldest silent connection was closed");
        assert!(gone.is_empty(), "and it was told nothing");
        drop(idle);
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_reader_that_takes_a_file_too_slowly_is_cut_off() {
        const SIZE: u64 = 32 * 1024 * 1024;
        let dir = scratch("server-slow-reader");
        let apps = Apps::at(dir.join("apps"));
        app_with_a_large_file(&apps, "big-app", SIZE);
        // 32 MiB at 16 MiB a second and 400 ms of grace: 2.4 seconds for the whole file.
        let tuning = Tuning {
            write_step: Duration::from_millis(400),
            write_rate: 16 * 1024 * 1024,
            ..Tuning::default()
        };
        let server = Server::start_tuned(apps, opts(dir.join("cache"), true), tuning)
            .await
            .unwrap();
        let port = server.port();
        let request =
            format!("GET /a/big-app/files/large.mp4 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");

        // A reader that keeps up gets all of it.
        let whole = send(port, request.as_bytes()).await;
        assert_eq!(whole.status, 200);
        assert_eq!(whole.body.len() as u64, SIZE);

        // A reader that takes 32 KiB every 50 ms would need 51 seconds. Every single write
        // still makes progress, so only the limit on the whole answer can end it.
        let mut slow = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        slow.write_all(request.as_bytes()).await.unwrap();
        let started = std::time::Instant::now();
        let mut taken: u64 = 0;
        let mut chunk = vec![0u8; 32 * 1024];
        let ended = loop {
            if started.elapsed() > Duration::from_secs(20) {
                break false;
            }
            match slow.read(&mut chunk).await {
                Ok(0) | Err(_) => break true,
                Ok(n) => taken += n as u64,
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert!(ended, "the server ended the answer");
        assert!(
            taken < SIZE,
            "before the whole file was taken ({taken} bytes)"
        );
        assert_eq!(get(port, "/od/sdk.js").await.status, 200);
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn after_the_pause_the_same_app_may_run_again() {
        struct Echo;
        #[async_trait]
        impl Runner for Echo {
            async fn run(&self, app: &str, task: &str) -> Result<String, String> {
                Ok(format!("{app} did: {task}"))
            }
        }
        let dir = scratch("server-gap");
        let apps = Apps::at(dir.join("apps"));
        app(&apps, "runner-app");
        apps.allow("runner-app", "computer", true).unwrap();
        let tuning = Tuning {
            run_gap: Duration::from_millis(1500),
            ..Tuning::default()
        };
        let mut options = opts(dir.join("cache"), true);
        options.runner = Some(Arc::new(Echo));
        let server = Server::start_tuned(apps, options, tuning).await.unwrap();
        let body = br#"{"app":"runner-app","task":"open the notes"}"#;
        let post = |body: &'static [u8]| {
            let request = format!(
                "POST /od/api/run HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-OpenDive-Key: {}\r\nContent-Length: {}\r\n\r\n",
                server.port(),
                server.key(),
                body.len()
            );
            let mut bytes = request.into_bytes();
            bytes.extend_from_slice(body);
            bytes
        };
        let first = send(server.port(), &post(body)).await;
        assert_eq!(first.status, 200, "{}", first.text());
        assert!(first.text().contains("runner-app did: open the notes"));
        assert_eq!(send(server.port(), &post(body)).await.status, 403);
        tokio::time::sleep(Duration::from_millis(1700)).await;
        assert_eq!(send(server.port(), &post(body)).await.status, 200);
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn files_under(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(next) = todo.pop() {
            for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    todo.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_redirect_from_the_package_host_is_not_followed() {
        let upstream = Upstream::start().await;
        let elsewhere = Upstream::start().await;
        elsewhere.put("/evil.js", 200, b"evil();");
        upstream.put("/npm/left-pad@1.0.0/index.js", 200, b"other package");
        let away = format!("{}/evil.js", elsewhere.base());
        upstream.put_redirect("/npm/@mediapipe/tasks-vision@1.4.0/away.js", &away);
        upstream.put_redirect(
            "/npm/@mediapipe/tasks-vision@1.4.0/other.js",
            "/npm/left-pad@1.0.0/index.js",
        );
        upstream.put_redirect("/m/face.task", &away);
        let dir = scratch("server-redirect");
        let apps = Apps::at(dir.join("apps"));
        let server =
            Server::start_tuned(apps, opts(dir.join("cache"), false), tuned(&upstream, 4096))
                .await
                .unwrap();
        for path in [
            "/od/vendor/tasks-vision/away.js",
            "/od/vendor/tasks-vision/other.js",
            "/od/vendor/models/face.task",
        ] {
            let reply = get(server.port(), path).await;
            assert_eq!(reply.status, 502, "{path}: {}", reply.text());
            assert!(!reply.text().contains("evil"), "{path}");
            assert!(!reply.text().contains("other package"), "{path}");
        }
        assert_eq!(elsewhere.hits(), 0, "the other host was never asked");
        assert!(
            !upstream.paths().iter().any(|p| p.contains("left-pad")),
            "the other package was never asked for"
        );
        let kept = files_under(&dir.join("cache"));
        assert!(kept.is_empty(), "nothing was kept: {kept:?}");
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_download_that_stops_early_is_not_served_now_or_later() {
        let upstream = Upstream::start().await;
        let path = "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.wasm";
        upstream.put_short(path, 3000, &[7u8; 1000]);
        upstream.put_short("/m/face.task", 3000, &[8u8; 10]);
        let dir = scratch("server-short");
        let apps = Apps::at(dir.join("apps"));
        let server =
            Server::start_tuned(apps, opts(dir.join("cache"), false), tuned(&upstream, 4096))
                .await
                .unwrap();
        let port = server.port();
        for round in 0..2 {
            for address in [
                "/od/vendor/tasks-vision/wasm/vision.wasm",
                "/od/vendor/models/face.task",
            ] {
                let reply = get(port, address).await;
                assert_eq!(reply.status, 502, "round {round} {address}");
                assert!(reply.body.len() < 200, "no part of the file is sent");
            }
        }
        assert_eq!(upstream.hits(), 4, "each try asked the host again");
        let kept = files_under(&dir.join("cache"));
        assert!(kept.is_empty(), "no part was kept: {kept:?}");
        // When the host is well again the whole file comes through.
        upstream.put(path, 200, &[7u8; 3000]);
        let whole = get(port, "/od/vendor/tasks-vision/wasm/vision.wasm").await;
        assert_eq!(whole.status, 200);
        assert_eq!(whole.body, vec![7u8; 3000]);
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_cannot_use_the_cache_to_send_words_to_the_package_host() {
        let upstream = Upstream::start().await;
        upstream.put("/npm/@mediapipe/tasks-vision@1.4.0/real.js", 200, b"ok");
        upstream.put("/m/face.task", 200, &[5u8; 100]);
        let dir = scratch("server-misses");
        let apps = Apps::at(dir.join("apps"));
        let server =
            Server::start_tuned(apps, opts(dir.join("cache"), false), tuned(&upstream, 4096))
                .await
                .unwrap();
        let port = server.port();
        // What the camera saw, spelled into file names that the package does not have.
        let mut statuses = Vec::new();
        for i in 0..80 {
            let reply = get(
                port,
                &format!("/od/vendor/tasks-vision/secret-words-{i}/frame-{i}.js"),
            )
            .await;
            statuses.push(reply.status);
        }
        let went_out = upstream.hits();
        assert!(
            went_out <= 20,
            "{went_out} of 80 made-up paths reached the package host"
        );
        assert!(statuses[..went_out].iter().all(|s| *s == 404));
        assert!(statuses[went_out..].iter().all(|s| *s == 503));
        // A model is at a fixed address and carries no words, so it still comes.
        assert_eq!(get(port, "/od/vendor/models/face.task").await.status, 200);
        // Other ways to bend the address never go out at all.
        let before = upstream.hits();
        for path in [
            "/od/vendor/tasks-vision/a@b.js",
            "/od/vendor/tasks-vision/a%40b.js",
            "/od/vendor/tasks-vision/a+esm",
            "/od/vendor/tasks-vision/x.js/",
            "/od/vendor/tasks-vision/",
            "/od/vendor/tasks-vision",
            "/od/vendor/tasks-vision@1.3.0/real.js",
            "/od/vendor/tasks-vision@latest/real.js",
            "/od/vendor/left-pad/index.js",
            "/od/vendor/left-pad@1.0.0/index.js",
            "/od/vendor/tasks-vision/..%2f..%2fleft-pad@1.0.0/index.js",
            "/od/vendor/tasks-vision/../left-pad/index.js",
            "/od/vendor/tasks-vision/a/b/c/d/e/f/g/h/i.js",
            "/od/vendor/models/face.task/extra",
            "/od/vendor/models/FACE.TASK",
            "/od/vendor/models/nothing.task",
            "/od/vendor/models/",
        ] {
            let reply = get(port, path).await;
            assert_eq!(reply.status, 404, "{path}");
        }
        let fragment = get(port, "/od/vendor/tasks-vision/real.js#@evil.example/x").await;
        assert_eq!(fragment.status, 400);
        assert_eq!(upstream.hits(), before, "none of these reached the host");
        server.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
