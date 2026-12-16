// Which request gets which answer.
// Invariants: a request is answered only when its Host header names this server as 127.0.0.1
// or localhost with its own port, and when the browser does not mark it as coming from another
// website (by Sec-Fetch-Site, or by Origin when that header is missing); a request for a
// service worker's script is refused, so no mini app stays behind after its page is closed;
// everything under /od/api/ needs a key, compared in constant time: the server's own key opens
// it all, a page's key opens it only for the app that page belongs to; the one exception is a
// ping with a nonce, which gives away nothing but a proof that this server holds its key; a
// path is cut into plain segments before it is used, so it cannot climb out of an app's folder
// or the cache; the only things served are the built-in page and scripts, files inside an
// app's own folder (never as a script or a page), and the vendor cache; a task runs on the
// computer only for an app the user allowed, one at a time, with a pause between two runs of
// the same app.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::http::{
    content_type, file_response, media_type, Body, Method, Request, Response, HTML, JS, JSON,
    NO_STORE, REVALIDATE, SDK_JS, SHELL_HTML, TICK_JS, VENDOR_JSON,
};
use crate::keys::{looks_like_key, page_key, proof, same_bytes};
use crate::names::valid_name;
use crate::server::{AppEvent, Runner};
use crate::store::{clip, unseen, Apps};
use crate::vendor::{Cache, Hit, Miss, Wanted};

/// The states a page may report.
const STATES: [&str; 4] = ["loaded", "running", "stopped", "error"];
/// The levels a log line may have.
const LEVELS: [&str; 3] = ["info", "warn", "error"];
/// The longest task a mini app may ask for, in characters.
pub const TASK_MAX: usize = 500;
/// The longest detail of a state, log line or summary passed on, in characters.
const TEXT_MAX: usize = 4000;
/// How deep a path under an app's `files` folder may go.
const DEPTH_MAX: usize = 6;

/// The tasks mini apps ask OpenDive to carry out: one at a time, and not too often.
pub(crate) struct Runs {
    busy: tokio::sync::Mutex<()>,
    /// When each app's last run ended.
    ended: parking_lot::Mutex<HashMap<String, Instant>>,
    /// The pause between two runs of the same app.
    gap: Duration,
    /// The longest one run may take.
    limit: Duration,
}

impl Runs {
    pub(crate) fn new(gap: Duration, limit: Duration) -> Runs {
        Runs {
            busy: tokio::sync::Mutex::new(()),
            ended: parking_lot::Mutex::new(HashMap::new()),
            gap,
            limit,
        }
    }
}

/// What every connection shares.
pub(crate) struct Shared {
    pub apps: Apps,
    pub port: u16,
    /// The server's own key. Pages get keys made from it, never this one.
    pub key: String,
    pub cache: Cache,
    pub runner: Option<Arc<dyn Runner>>,
    pub events: broadcast::Sender<AppEvent>,
    pub runs: Runs,
    /// When a page last spoke to the server with its key.
    pub heard: Arc<parking_lot::Mutex<Instant>>,
}

/// The answer to one request.
pub(crate) async fn answer(shared: &Shared, req: &Request) -> Response {
    if !host_ok(req.header("host"), shared.port) {
        return Response::plain(403, "This server answers only as 127.0.0.1 or localhost.");
    }
    let host = req.header("host").unwrap_or("");
    if from_another_site(req.header("sec-fetch-site"), req.header("origin"), host) {
        return Response::plain(
            403,
            "A mini app cannot be opened or used from another website.",
        );
    }
    if for_a_service_worker(req) {
        return Response::plain(403, "A mini app cannot leave a service worker behind.");
    }
    let Some(segments) = segments(&req.path) else {
        return nothing();
    };
    let reads = matches!(req.method, Method::Get | Method::Head);
    match segments.as_slice() {
        ["od", "api", what] => api(shared, req, what).await,
        _ if !reads => Response::plain(405, "This address only answers GET."),
        ["a", name] if is_app(shared, name) => {
            // The page's own addresses are relative to the folder, so it needs the slash.
            let query = match req.query.as_str() {
                "" => String::new(),
                q => format!("?{q}"),
            };
            Response::plain(308, "The page is one level down.")
                .with("Location", format!("/a/{name}/{query}"))
        }
        ["a", name, ""] if is_app(shared, name) => Response::fixed(HTML, SHELL_HTML),
        ["a", name, "app.js"] => match shared.apps.get(name) {
            Some(app) => Response {
                status: 200,
                content_type: JS,
                cache: NO_STORE,
                extra: Vec::new(),
                body: Body::Bytes(app.code.into_bytes()),
            },
            None => nothing(),
        },
        ["a", name, "files", rest @ ..] if !rest.is_empty() && rest.len() <= DEPTH_MAX => {
            let mut rel = vec!["files"];
            rel.extend_from_slice(rest);
            match shared.apps.real_file(name, &rel) {
                Some(path) => {
                    let kind = media_type(rest[rest.len() - 1]);
                    file_response(&path, kind, NO_STORE, None, req)
                }
                None => nothing(),
            }
        }
        ["od", "sdk.js"] => Response::fixed(JS, SDK_JS),
        ["od", "tick.js"] => Response::fixed(JS, TICK_JS),
        ["od", "vendor.json"] => Response::fixed(JSON, VENDOR_JSON),
        ["od", "vendor", "models", file] => vendor(shared, Wanted::Model(file), file, req).await,
        ["od", "vendor", key, path @ ..] if !path.is_empty() => {
            let wanted = Wanted::Package { key, path };
            vendor(shared, wanted, path[path.len() - 1], req).await
        }
        _ => nothing(),
    }
}

fn nothing() -> Response {
    Response::plain(404, "There is nothing at this address.")
}

fn is_app(shared: &Shared, name: &str) -> bool {
    shared.apps.manifest(name).is_some()
}

/// A website must not reach this server through a name of its own that points at 127.0.0.1,
/// so only the two names the user's own browser uses are answered.
fn host_ok(host: Option<&str>, port: u16) -> bool {
    host.is_some_and(|host| {
        host == format!("127.0.0.1:{port}")
            || host.eq_ignore_ascii_case(&format!("localhost:{port}"))
    })
}

/// Browsers say where a request comes from. One that starts on another website (a link, a
/// script, a picture tag, a WebSocket) is refused, so no site can open a mini app or make the
/// cache fetch. Sec-Fetch-Site is the browser's own word and a page cannot set it, so it
/// decides when it is there. A browser that does not send it, and a WebSocket handshake, still
/// send Origin with everything but a plain GET: that must then be this server's own address.
/// A request with neither (a command line tool, an old browser's GET) passes this check.
fn from_another_site(sec_fetch_site: Option<&str>, origin: Option<&str>, host: &str) -> bool {
    match sec_fetch_site {
        Some(site) => {
            !site.eq_ignore_ascii_case("same-origin") && !site.eq_ignore_ascii_case("none")
        }
        None => origin.is_some_and(|o| !o.eq_ignore_ascii_case(&format!("http://{host}"))),
    }
}

/// A service worker would stay behind after the page is closed and could answer the next load
/// of the page itself, with a page that carries no policy at all. The browser marks the
/// request for such a worker's script, and that request is refused whatever it asks for.
fn for_a_service_worker(req: &Request) -> bool {
    req.header("service-worker").is_some()
        || req
            .header("sec-fetch-dest")
            .is_some_and(|dest| dest.eq_ignore_ascii_case("serviceworker"))
}

/// The path cut at its slashes. None for anything but plain characters: a percent sign (an
/// encoded slash or dot), a backslash, a doubled slash and the segments "." and ".." all end
/// here. A slash at the end leaves one empty segment.
fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix('/')?;
    let plain = rest
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b));
    if !plain {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    let last = parts.len() - 1;
    let sound = parts
        .iter()
        .enumerate()
        .all(|(i, s)| (i == last || !s.is_empty()) && *s != "." && *s != "..");
    sound.then_some(parts)
}

async fn vendor(shared: &Shared, wanted: Wanted<'_>, file_name: &str, req: &Request) -> Response {
    match shared.cache.file(wanted).await {
        Ok(hit) => {
            let etag = etag(&hit);
            file_response(&hit.path, content_type(file_name), REVALIDATE, etag, req)
        }
        Err(Miss::NotPinned) => Response::plain(404, "This is not a file OpenDive serves."),
        Err(Miss::NotFound) => Response::plain(404, "The package does not have this file."),
        Err(Miss::Offline) => Response::plain(
            503,
            "This file is not on this computer yet, and fetching is turned off.",
        ),
        Err(Miss::Spent) => Response::plain(
            503,
            "Too many files that the package does not have were asked for. Try again later.",
        ),
        Err(Miss::TooLarge) => Response::plain(502, "The file is larger than OpenDive accepts."),
        Err(Miss::Upstream(why)) => {
            Response::plain(502, &format!("The file could not be fetched: {why}."))
        }
        Err(Miss::Disk(why)) => Response::plain(500, &format!("The file could not be kept: {why}")),
    }
}

/// Names one copy of a cached file: what pins it, its size and when it was written.
fn etag(hit: &Hit) -> Option<String> {
    let meta = std::fs::metadata(&hit.path).ok()?;
    let written = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!("\"{}-{:x}-{:x}\"", hit.pin, meta.len(), written))
}

fn refused(status: u16, why: &str) -> Response {
    Response::json(status, &json!({ "ok": false, "why": why }))
}

fn done() -> Response {
    Response::json(200, &json!({ "ok": true }))
}

async fn api(shared: &Shared, req: &Request, what: &str) -> Response {
    let reads = matches!(req.method, Method::Get | Method::Head);
    // The one question that needs no key: is this the server that holds the key?
    if let ("ping", true, Some(nonce)) = (what, reads, req.query_value("n")) {
        return prove(shared, nonce);
    }
    let given = req.header("x-opendive-key").unwrap_or("");
    // Nothing of the request is looked at for a caller that does not even show a key.
    if !looks_like_key(given) {
        return no_key();
    }
    let body: Option<Value> = match reads {
        true => None,
        false => serde_json::from_slice(&req.body)
            .ok()
            .filter(Value::is_object),
    };
    let named = match (what, reads) {
        ("app", true) => req.query_value("name"),
        ("state" | "log" | "run", false) => body.as_ref().and_then(|b| b["app"].as_str()),
        _ => None,
    };
    if !key_fits(shared, given, named) {
        return no_key();
    }
    // A request that names an app comes from that app's page: it is still open.
    if named.is_some() {
        *shared.heard.lock() = Instant::now();
    }
    match (what, reads) {
        ("ping", true) => Response::json(200, &json!({ "ok": true, "pid": std::process::id() })),
        ("app", true) => match shared.apps.manifest(named.unwrap_or("")) {
            Some(manifest) => Response::json(200, &json!(manifest)),
            None => refused(404, "There is no mini app with this name."),
        },
        ("state", false) => state(shared, body.as_ref()),
        ("log", false) => log(shared, body.as_ref()),
        ("run", false) => run(shared, body.as_ref()).await,
        ("ping" | "app", false) => refused(405, "This address only answers GET."),
        ("state" | "log" | "run", true) => refused(405, "This address only answers POST."),
        _ => refused(404, "There is nothing at this address."),
    }
}

fn no_key() -> Response {
    refused(401, "The key is missing or wrong.")
}

/// Whether the key a request shows opens the API for the app it names. The server's own key
/// opens it for every app and for the addresses that name none. A page's key opens it only
/// for the app that page was opened for, so a mini app cannot speak or act for another.
fn key_fits(shared: &Shared, given: &str, app: Option<&str>) -> bool {
    if same_bytes(given.as_bytes(), shared.key.as_bytes()) {
        return true;
    }
    app.is_some_and(|app| {
        valid_name(app) && same_bytes(given.as_bytes(), page_key(&shared.key, app).as_bytes())
    })
}

/// Answer a ping that carries a nonce: say which process this is and prove that it holds the
/// key, without showing the key. `running` asks this before it trusts `.server.json`, so a
/// program that only took over a dead server's port is not mistaken for it.
fn prove(shared: &Shared, nonce: &str) -> Response {
    if !looks_like_key(nonce) {
        return refused(400, "The nonce must be 32 hex characters.");
    }
    let shown = json!({
        "ok": true,
        "pid": std::process::id(),
        "proof": proof(&shared.key, nonce),
    });
    Response::json(200, &shown)
}

/// The body as a JSON object and the app it names, when that app exists.
fn body_of(shared: &Shared, body: Option<&Value>) -> Result<(Value, String), Response> {
    let value = body
        .cloned()
        .ok_or_else(|| refused(400, "The body must be a JSON object."))?;
    let app = value["app"].as_str().unwrap_or("").to_string();
    if !valid_name(&app) || !is_app(shared, &app) {
        return Err(refused(404, "There is no mini app with this name."));
    }
    Ok((value, app))
}

/// Text from a page, made safe to print: a string as it is, anything else as JSON, clipped,
/// with control characters and other unseen marks (all but line breaks and tabs) replaced.
fn text_of(value: &Value) -> String {
    let text = match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    clip(&text, TEXT_MAX)
        .chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if unseen(c) => ' ',
            c => c,
        })
        .collect()
}

fn state(shared: &Shared, body: Option<&Value>) -> Response {
    let (value, app) = match body_of(shared, body) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let state = value["state"].as_str().unwrap_or("");
    if !STATES.contains(&state) {
        return refused(400, "The state must be loaded, running, stopped or error.");
    }
    // Nobody listening is fine: the host may not care.
    let _ = shared.events.send(AppEvent::State {
        app,
        state: state.to_string(),
        detail: text_of(&value["detail"]),
    });
    done()
}

fn log(shared: &Shared, body: Option<&Value>) -> Response {
    let (value, app) = match body_of(shared, body) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let level = value["level"].as_str().unwrap_or("info");
    if !LEVELS.contains(&level) {
        return refused(400, "The level must be info, warn or error.");
    }
    let _ = shared.events.send(AppEvent::Log {
        app,
        level: level.to_string(),
        text: text_of(&value["text"]),
    });
    done()
}

/// Whether a run that ended at `ended` is too recent for another to start at `now`.
fn too_soon(ended: Option<Instant>, now: Instant, gap: Duration) -> bool {
    ended.is_some_and(|at| now.saturating_duration_since(at) < gap)
}

async fn run(shared: &Shared, body: Option<&Value>) -> Response {
    let (value, app) = match body_of(shared, body) {
        Ok(found) => found,
        Err(response) => return response,
    };
    // Read from disk each time, so taking the permission back works at once.
    let allowed = shared
        .apps
        .manifest(&app)
        .is_some_and(|m| m.allowed.iter().any(|a| a == "computer"));
    if !allowed {
        return refused(
            403,
            "This mini app is not allowed to use the computer. Allow it in OpenDive first.",
        );
    }
    let Some(runner) = shared.runner.as_ref() else {
        return refused(
            403,
            "OpenDive is not set up to carry out tasks for mini apps here.",
        );
    };
    let task = crate::store::one_line(value["task"].as_str().unwrap_or(""), TASK_MAX + 1);
    if task.is_empty() {
        return refused(403, "The task is empty.");
    }
    if task.chars().count() > TASK_MAX {
        return refused(403, "A task is at most 500 characters.");
    }
    let Ok(_busy) = shared.runs.busy.try_lock() else {
        return refused(
            403,
            "Another task is being carried out. Try again when it is done.",
        );
    };
    let last = shared.runs.ended.lock().get(&app).copied();
    if too_soon(last, Instant::now(), shared.runs.gap) {
        return refused(403, "Wait a few seconds between two tasks.");
    }

    let outcome = tokio::time::timeout(shared.runs.limit, runner.run(&app, &task)).await;
    shared.runs.ended.lock().insert(app, Instant::now());
    match outcome {
        Ok(Ok(summary)) => Response::json(
            200,
            &json!({ "ok": true, "summary": text_of(&Value::String(summary)) }),
        ),
        Ok(Err(why)) => refused(500, &text_of(&Value::String(why))),
        Err(_) => refused(504, "The task took too long and was stopped."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_servers_own_names_are_answered() {
        assert!(host_ok(Some("127.0.0.1:47800"), 47800));
        assert!(host_ok(Some("localhost:47800"), 47800));
        assert!(host_ok(Some("LocalHost:47800"), 47800));
        for bad in [
            "127.0.0.1",
            "127.0.0.1:47801",
            "localhost",
            "evil.example:47800",
            "127.0.0.1.evil.example:47800",
            "127.0.0.1:47800.evil.example",
            "[::1]:47800",
            "0.0.0.0:47800",
            "",
        ] {
            assert!(!host_ok(Some(bad), 47800), "{bad}");
        }
        assert!(!host_ok(None, 47800));
    }

    #[test]
    fn a_request_from_another_website_is_told_apart() {
        let host = "127.0.0.1:47800";
        let from = |site, origin| from_another_site(site, origin, host);
        assert!(!from(None, None));
        assert!(!from(Some("same-origin"), None));
        assert!(!from(Some("none"), None));
        assert!(from(Some("cross-site"), None));
        assert!(from(Some("same-site"), None));
        assert!(from(Some(""), None));
        // The browser's own word decides when it is there.
        assert!(!from(Some("same-origin"), Some("null")));
        assert!(from(Some("cross-site"), Some("http://127.0.0.1:47800")));
        // Without it, an Origin must be this server's own address.
        assert!(!from(None, Some("http://127.0.0.1:47800")));
        assert!(!from(None, Some("HTTP://127.0.0.1:47800")));
        for other in [
            "https://evil.example",
            "http://127.0.0.1:47801",
            "http://localhost:47800",
            "https://127.0.0.1:47800",
            "http://127.0.0.1:47800.evil.example",
            "http://127.0.0.1:47800/",
            "null",
            "",
        ] {
            assert!(from(None, Some(other)), "{other}");
        }
        assert!(!from_another_site(
            None,
            Some("http://localhost:47800"),
            "localhost:47800"
        ));
    }

    #[test]
    fn a_path_is_cut_into_plain_segments_or_refused() {
        assert_eq!(
            segments("/a/focus-guard/").unwrap(),
            ["a", "focus-guard", ""]
        );
        assert_eq!(segments("/od/sdk.js").unwrap(), ["od", "sdk.js"]);
        assert_eq!(segments("/").unwrap(), [""]);
        for bad in [
            "",
            "a/b",
            "/a/../b",
            "/a/./b",
            "/a//b",
            "//a",
            "/a/%2e%2e/b",
            "/a/..%2fb",
            "/a/b%2Fc",
            "/a\\b",
            "/a/b c",
            "/a/b?c",
            "/a/~b",
            "/a/b:c",
            "/a/caf\u{e9}",
            "/a/b\0",
            "/a/..",
        ] {
            assert!(segments(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn text_from_a_page_is_clipped_and_cannot_steer_a_terminal() {
        assert_eq!(text_of(&json!("a\u{1b}[31mb\nc\td")), "a [31mb\nc\td");
        assert_eq!(
            text_of(&json!("a\u{202e}b\u{2028}c\u{200b}d\u{e0041}e\r")),
            "a b c d e "
        );
        assert_eq!(text_of(&json!(null)), "");
        assert_eq!(text_of(&json!({"a": 1})), "{\"a\":1}");
        assert_eq!(text_of(&json!(5)), "5");
        assert_eq!(text_of(&json!("x".repeat(9000))).chars().count(), TEXT_MAX);
    }

    #[test]
    fn two_runs_of_one_app_need_a_pause() {
        let gap = Duration::from_secs(5);
        let now = Instant::now();
        assert!(!too_soon(None, now, gap));
        assert!(too_soon(Some(now), now, gap));
        assert!(too_soon(Some(now), now + Duration::from_millis(4999), gap));
        assert!(!too_soon(Some(now), now + Duration::from_secs(5), gap));
    }
}
