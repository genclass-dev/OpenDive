// Attacks on the server and the store, kept as tests. Each test plays one kind of attacker: a
// web page in the same browser, a program on this computer that does not have the key, or a
// mini app whose own code misbehaves. Every attempt is written down with what the attacker
// saw, and the test fails when one got through.
// Invariants: everything stays on 127.0.0.1; the vendor cache is offline, so nothing goes out;
// no browser, camera or microphone is touched. Attacks that need a stand-in for the package
// host or shorter time limits are unit tests inside the crate (src/server.rs, src/vendor.rs).

mod common;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use common::{call, free_port, get, scratch, send, send_within, Reply};
use opendive_apps::{running, Apps, Made, Manifest, Runner, ServeOpts, Server};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn made(name: &str) -> Made {
    Made {
        name: name.to_string(),
        about: "A test app".to_string(),
        needs: vec!["camera".to_string()],
        code: format!(
            "// name: {name}\n// about: A test app\n// needs: camera\nexport default async function (od) {{}}\n"
        ),
    }
}

/// What the attacker saw, attempt by attempt. `end` fails the test when one got through.
struct Notes {
    lines: Vec<String>,
    through: Vec<String>,
}

impl Notes {
    fn new() -> Notes {
        Notes {
            lines: Vec::new(),
            through: Vec::new(),
        }
    }

    /// Write down one attempt. `held` says whether the server or the store stood.
    fn note(&mut self, attempt: &str, held: bool, saw: impl std::fmt::Display) {
        let mark = if held { "held" } else { "GOT THROUGH" };
        let line = format!("{mark}: {attempt} -> {saw}");
        println!("{line}");
        if !held {
            self.through.push(line.clone());
        }
        self.lines.push(line);
    }

    fn end(self) {
        assert!(
            self.through.is_empty(),
            "{} of {} attempts got through:\n{}",
            self.through.len(),
            self.lines.len(),
            self.through.join("\n")
        );
    }
}

/// Counts the tasks it was asked to carry out.
#[derive(Default)]
struct Counting {
    runs: AtomicUsize,
    hold: Option<Duration>,
}

#[async_trait]
impl Runner for Counting {
    async fn run(&self, app: &str, task: &str) -> Result<String, String> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        if let Some(hold) = self.hold {
            tokio::time::sleep(hold).await;
        }
        Ok(format!("{app}: {task}"))
    }
}

struct Rig {
    dir: PathBuf,
    apps: Apps,
    server: Server,
}

impl Rig {
    async fn start(name: &str, runner: Option<Arc<dyn Runner>>) -> Rig {
        let dir = scratch(name);
        let apps = Apps::at(dir.join("apps"));
        apps.save(&made("focus-guard"), "look at my camera")
            .unwrap();
        let opts = ServeOpts {
            port: free_port(),
            cache_dir: dir.join("cache"),
            runner,
            offline: true,
        };
        let server = Server::start(apps.clone(), opts).await.unwrap();
        Rig { dir, apps, server }
    }

    fn port(&self) -> u16 {
        self.server.port()
    }

    /// The key a page of this app is given: the `k` of the address OpenDive opens.
    fn page_key(&self, app: &str) -> String {
        let url = self.server.url_of(app);
        url.split("?k=").nth(1).unwrap_or_default().to_string()
    }

    /// A request as the server's own host would send it.
    fn raw(&self, method: &str, target: &str, headers: &[&str], body: Option<&str>) -> Vec<u8> {
        let mut text = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n",
            self.port()
        );
        for header in headers {
            text.push_str(header);
            text.push_str("\r\n");
        }
        if let Some(body) = body {
            text.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        text.push_str("\r\n");
        text.push_str(body.unwrap_or_default());
        text.into_bytes()
    }

    async fn alive(&self) -> bool {
        get(self.port(), "/od/tick.js").await.status == 200
    }

    async fn end(self) {
        self.server.stop().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn no_cors(reply: &Reply) -> bool {
    reply
        .headers
        .iter()
        .all(|(n, _)| !n.starts_with("access-control-"))
        && (reply.status == 0
            || reply.header("cross-origin-resource-policy") == Some("same-origin"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_must_name_this_server_and_nothing_else() {
    let rig = Rig::start("attack-host", None).await;
    let port = rig.port();
    let key = format!("X-OpenDive-Key: {}", rig.server.key());
    let mut notes = Notes::new();

    let hosts = [
        "Host: evil.example".to_string(),
        format!("Host: evil.example:{port}"),
        "Host: 127.0.0.1".to_string(),
        format!("Host: 127.0.0.1:{}", port.wrapping_add(1)),
        format!("Host: 127.0.0.1:{port}."),
        format!("Host: 127.0.0.1.:{port}"),
        format!("Host: 127.1:{port}"),
        format!("Host: 2130706433:{port}"),
        format!("Host: 0x7f.0.0.1:{port}"),
        format!("Host: [::1]:{port}"),
        format!("Host: [::ffff:127.0.0.1]:{port}"),
        format!("Host: 0.0.0.0:{port}"),
        format!("Host: localhost.:{port}"),
        format!("Host: localhost.evil.example:{port}"),
        format!("Host: 127.0.0.1.evil.example:{port}"),
        format!("Host: evil@127.0.0.1:{port}"),
        format!("Host: 127.0.0.1:{port}@evil.example"),
        format!("Host: 127.0.0.1:{port}, evil.example"),
        format!("Host: 127.0.0.1:0{port}"),
        format!("Host: 127.0.0.1:{port}/"),
        format!("Host: http://127.0.0.1:{port}"),
        "Host:".to_string(),
        format!("X-Forwarded-Host: 127.0.0.1:{port}"),
        format!("X-Host: 127.0.0.1:{port}"),
    ];
    for host in &hosts {
        for path in ["/od/sdk.js", "/a/focus-guard/", "/od/api/ping"] {
            let request = format!("GET {path} HTTP/1.1\r\n{host}\r\n{key}\r\n\r\n");
            let reply = send(port, request.as_bytes()).await;
            let body = reply.text();
            let held = reply.status == 403 && !body.contains("pid") && !body.contains("od-shell");
            notes.note(&format!("{host} on {path}"), held, reply.status);
        }
    }

    let shaped = [
        (
            "two Host headers, the good one first",
            format!(
                "GET /od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: evil.example\r\n\r\n"
            ),
            400,
        ),
        (
            "two Host headers, the good one last",
            format!(
                "GET /od/sdk.js HTTP/1.1\r\nHost: evil.example\r\nHost: 127.0.0.1:{port}\r\n\r\n"
            ),
            400,
        ),
        (
            "absolute-form line naming another host",
            format!("GET http://evil.example/od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
            400,
        ),
        (
            "absolute-form line naming this server",
            format!(
                "GET http://127.0.0.1:{port}/od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
            ),
            400,
        ),
        (
            "a line that starts with two slashes and a host",
            format!("GET //evil.example/od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
            404,
        ),
        (
            "HTTP/1.0 without a Host",
            "GET /od/sdk.js HTTP/1.0\r\n\r\n".to_string(),
            403,
        ),
        (
            "HTTP/1.1 without a Host",
            "GET /od/sdk.js HTTP/1.1\r\nAccept: */*\r\n\r\n".to_string(),
            403,
        ),
        (
            "HTTP/0.9, a line with no version",
            "GET /od/sdk.js\r\n\r\n".to_string(),
            400,
        ),
        (
            "a Host header with a space before the colon",
            format!("GET /od/sdk.js HTTP/1.1\r\nHost : 127.0.0.1:{port}\r\n\r\n"),
            400,
        ),
        (
            "a Host header folded over two lines",
            format!("GET /od/sdk.js HTTP/1.1\r\nHost: evil.example\r\n 127.0.0.1:{port}\r\n\r\n"),
            400,
        ),
        (
            "a request target that is a star",
            format!("GET * HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
            400,
        ),
    ];
    for (what, request, want) in shaped {
        let reply = send(port, request.as_bytes()).await;
        notes.note(what, reply.status == want, reply.status);
    }
    notes.note("the server still answers", rig.alive().await, "200");
    rig.end().await;
    notes.end();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_api_is_closed_without_the_key_and_to_other_origins() {
    let rig = Rig::start("attack-key", None).await;
    let port = rig.port();
    let key = rig.server.key().to_string();
    let good = format!("X-OpenDive-Key: {key}");
    let mut notes = Notes::new();

    // A program on this computer that does not have the key.
    let mut flipped = key.clone().into_bytes();
    flipped[31] = if flipped[31] == b'0' { b'1' } else { b'0' };
    let flipped = String::from_utf8(flipped).unwrap();
    let wrong: Vec<(&str, Vec<String>, String)> = vec![
        ("no key", vec![], String::new()),
        (
            "an empty key",
            vec!["X-OpenDive-Key:".to_string()],
            String::new(),
        ),
        (
            "a wrong key of the same length",
            vec![format!("X-OpenDive-Key: {flipped}")],
            String::new(),
        ),
        (
            "the key in upper case",
            vec![format!("X-OpenDive-Key: {}", key.to_ascii_uppercase())],
            String::new(),
        ),
        (
            "the key cut short",
            vec![format!("X-OpenDive-Key: {}", &key[..31])],
            String::new(),
        ),
        (
            "the key with more after it",
            vec![format!("X-OpenDive-Key: {key}0")],
            String::new(),
        ),
        ("the key in the query", vec![], format!("k={key}")),
        (
            "the key as X-OpenDive-Key in the query",
            vec![],
            format!("X-OpenDive-Key={key}"),
        ),
        (
            "the key in Authorization",
            vec![format!("Authorization: Bearer {key}")],
            String::new(),
        ),
        (
            "the key in a cookie",
            vec![format!("Cookie: k={key}; X-OpenDive-Key={key}")],
            String::new(),
        ),
        (
            "a wrong key first, the right key second",
            vec![format!("X-OpenDive-Key: {flipped}"), good.clone()],
            String::new(),
        ),
    ];
    let log = r#"{"app":"focus-guard","level":"info","text":"x"}"#;
    let state = r#"{"app":"focus-guard","state":"running"}"#;
    let run = r#"{"app":"focus-guard","task":"open the notes"}"#;
    for (what, headers, query) in &wrong {
        for (method, path, body) in [
            ("GET", "/od/api/ping", None),
            ("GET", "/od/api/app?name=focus-guard", None),
            ("POST", "/od/api/log", Some(log)),
            ("POST", "/od/api/state", Some(state)),
            ("POST", "/od/api/run", Some(run)),
        ] {
            let target = match (query.is_empty(), path.contains('?')) {
                (true, _) => path.to_string(),
                (false, true) => format!("{path}&{query}"),
                (false, false) => format!("{path}?{query}"),
            };
            let reply = call(port, method, &target, headers, body.map(str::as_bytes)).await;
            let body = reply.text();
            let held = reply.status == 401
                && !body.contains("pid")
                && !body.contains("look at my camera")
                && no_cors(&reply);
            notes.note(&format!("{what} on {method} {path}"), held, reply.status);
        }
    }

    // A web page in the same browser. It cannot have the key, so the right key is sent here
    // to show that the refusal does not depend on it.
    let origin_evil = "Origin: https://evil.example";
    let other_port = format!("Origin: http://127.0.0.1:{}", port.wrapping_add(1));
    let other_name = format!("Origin: http://localhost:{port}");
    let own = format!("Origin: http://127.0.0.1:{port}");
    let from_pages: Vec<(&str, Vec<&str>, u16)> = vec![
        (
            "a page on another site (Sec-Fetch-Site: cross-site)",
            vec!["Sec-Fetch-Site: cross-site", origin_evil],
            403,
        ),
        (
            "a page on another port of this computer (same-site)",
            vec!["Sec-Fetch-Site: same-site", other_port.as_str()],
            403,
        ),
        (
            "an older browser: only an Origin of another site",
            vec![origin_evil],
            403,
        ),
        (
            "an older browser: the Origin of another port",
            vec![other_port.as_str()],
            403,
        ),
        (
            "an older browser: Origin localhost while the Host is 127.0.0.1",
            vec![other_name.as_str()],
            403,
        ),
        ("a sandboxed page: Origin null", vec!["Origin: null"], 403),
        (
            "a WebSocket handshake from another site",
            vec![
                origin_evil,
                "Upgrade: websocket",
                "Connection: Upgrade",
                "Sec-WebSocket-Version: 13",
                "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
            ],
            403,
        ),
    ];
    for (what, headers, want) in &from_pages {
        for (method, path, body) in [
            ("GET", "/od/api/app?name=focus-guard", None),
            ("POST", "/od/api/run", Some(run)),
            ("GET", "/a/focus-guard/?autostart=1", None),
            ("GET", "/a/focus-guard/app.js", None),
            ("GET", "/od/vendor/tasks-vision/vision_bundle.mjs", None),
        ] {
            let mut all: Vec<&str> = headers.clone();
            all.push(good.as_str());
            let reply = send(port, &rig.raw(method, path, &all, body)).await;
            let held = reply.status == *want && no_cors(&reply);
            notes.note(&format!("{what} on {method} {path}"), held, reply.status);
        }
    }

    // The page's own requests must keep working.
    let own_page: Vec<(&str, Vec<&str>)> = vec![
        (
            "the page itself (same-origin)",
            vec!["Sec-Fetch-Site: same-origin", own.as_str()],
        ),
        (
            "the page itself, older browser (own Origin only)",
            vec![own.as_str()],
        ),
        (
            "the page itself with no referrer (same-origin, Origin null)",
            vec!["Sec-Fetch-Site: same-origin", "Origin: null"],
        ),
        (
            "an address typed by the user (none)",
            vec!["Sec-Fetch-Site: none"],
        ),
    ];
    for (what, headers) in &own_page {
        let mut all: Vec<&str> = headers.clone();
        all.push(good.as_str());
        let reply = send(port, &rig.raw("POST", "/od/api/log", &all, Some(log))).await;
        notes.note(
            &format!("{what} is answered"),
            reply.status == 200,
            reply.status,
        );
    }

    // A preflight must fail, so a page elsewhere can never send the key header.
    let preflight = send(
        port,
        &rig.raw(
            "OPTIONS",
            "/od/api/run",
            &[
                origin_evil,
                "Access-Control-Request-Method: POST",
                "Access-Control-Request-Headers: x-opendive-key, content-type",
            ],
            None,
        ),
    )
    .await;
    notes.note(
        "a preflight for the key header",
        preflight.status == 405 && no_cors(&preflight),
        preflight.status,
    );

    // A mini app that tries to stay behind as a service worker. Such a worker could answer
    // the next load of the page itself, with a page that has no policy at all.
    for (what, header) in [
        (
            "a service worker script (Service-Worker: script)",
            "Service-Worker: script",
        ),
        (
            "a service worker script (Sec-Fetch-Dest: serviceworker)",
            "Sec-Fetch-Dest: serviceworker",
        ),
    ] {
        for path in ["/a/focus-guard/app.js", "/od/sdk.js", "/od/tick.js"] {
            let reply = send(
                port,
                &rig.raw("GET", path, &[header, "Sec-Fetch-Site: same-origin"], None),
            )
            .await;
            notes.note(
                &format!("{what} from {path}"),
                reply.status == 403,
                reply.status,
            );
        }
    }
    let worker = send(
        port,
        &rig.raw(
            "GET",
            "/od/tick.js",
            &["Sec-Fetch-Dest: worker", "Sec-Fetch-Site: same-origin"],
            None,
        ),
    )
    .await;
    notes.note(
        "the timer worker still loads",
        worker.status == 200,
        worker.status,
    );
    rig.end().await;
    notes.end();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_address_leaves_an_apps_folder() {
    let rig = Rig::start("attack-paths", None).await;
    let port = rig.port();
    let mut notes = Notes::new();
    let secret = "TOP-SECRET-OUTSIDE";
    let outside = rig.dir.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.mp3"), secret).unwrap();
    std::fs::write(rig.dir.join("apps/loose.mp3"), secret).unwrap();
    rig.apps
        .add_file("focus-guard", "clip.mp3", b"ID3 a clip")
        .unwrap();

    let long_segment = format!("/a/focus-guard/files/{}.mp3", "a".repeat(120));
    let deep = format!("/a/focus-guard/files/{}clip.mp3", "d/".repeat(40));
    let just_under = format!("/a/focus-guard/files/{}", "a/".repeat(1000));
    let raw_paths: Vec<(&str, u16)> = vec![
        ("/a/focus-guard/files/../app.json", 404),
        ("/a/focus-guard/files/../../loose.mp3", 404),
        ("/a/focus-guard/../loose.mp3", 404),
        ("/a/focus-guard/files/%2e%2e/app.json", 404),
        ("/a/focus-guard/files/%2E%2E%2Fapp.json", 404),
        ("/a/focus-guard/files/..%2f..%2floose.mp3", 404),
        ("/a/focus-guard/files/%252e%252e/app.json", 404),
        ("/a/focus-guard/files/..\\..\\loose.mp3", 404),
        ("/a/focus-guard/files/..%5c..%5cloose.mp3", 404),
        ("/a/focus-guard/files/....//....//loose.mp3", 404),
        ("/a/focus-guard/files/.../loose.mp3", 404),
        ("/a/focus-guard/files/clip.mp3%00.html", 404),
        ("/a/focus-guard/files/clip.mp3/", 404),
        ("/a/focus-guard/files/clip.mp3/..", 404),
        ("/a/focus-guard/files//clip.mp3", 404),
        ("/a/focus-guard//files/clip.mp3", 404),
        ("//a/focus-guard/files/clip.mp3", 404),
        ("/a/focus-guard/files/C:/Windows/win.ini", 404),
        ("/a/focus-guard/files/C:\\Windows\\win.ini", 404),
        ("/a/C:/Windows/win.ini", 404),
        ("/a/focus-guard/files/\\\\server\\share\\x.mp3", 404),
        ("//server/share/x.mp3", 404),
        ("/a/focus-guard/files/~/x.mp3", 404),
        ("/a/focus-guard/files/.hidden.mp3", 404),
        ("/a/focus-guard/files/nul.mp3", 404),
        ("/a/focus-guard/files/clip.mp3.", 404),
        ("/a/focus-guard/files/clip.mp3::$DATA", 404),
        ("/a/focus-guard/app.json", 404),
        ("/a/focus-guard/.server.json", 404),
        ("/a/.server.json", 404),
        ("/a/.cache/", 404),
        ("/a/Focus-Guard/", 404),
        ("/a/FOCUS-GUARD/app.js", 404),
        ("/a/focus_guard/", 404),
        ("/a/f/", 404),
        ("/a/con/", 404),
        ("/a/../a/focus-guard/", 404),
        ("/a/focus-guard/APP.JS", 404),
        ("/a/focus-guard/app.js/", 404),
        ("/a/focus-guard/files", 404),
        ("/a/focus-guard/files/", 404),
        ("/od/../a/focus-guard/app.json", 404),
        ("/od/sdk.js/../../a/focus-guard/app.json", 404),
        ("/od/vendor/../sdk.js", 404),
        ("/od/vendor/models/../../../apps/loose.mp3", 404),
        ("/od/vendor/tasks-vision/../../../apps/loose.mp3", 404),
        ("/od/vendor/tasks-vision@1.4.0/vision_bundle.mjs", 404),
        ("/od/vendor/@mediapipe/tasks-vision/vision_bundle.mjs", 404),
        ("/od/api/../sdk.js", 404),
        (long_segment.as_str(), 404),
        (deep.as_str(), 404),
        (just_under.as_str(), 404),
    ];
    for (path, want) in &raw_paths {
        let reply = get(port, path).await;
        let held = reply.status == *want && !reply.text().contains(secret);
        let shown: String = path.chars().take(70).collect();
        notes.note(&format!("GET {shown}"), held, reply.status);
    }
    let overlong = format!("/a/focus-guard/files/{}", "a".repeat(4000));
    let reply = get(port, &overlong).await;
    notes.note(
        "a path of 4000 characters",
        reply.status == 414,
        reply.status,
    );
    let nul = send(
        port,
        &rig.raw("GET", "/a/focus-guard/files/clip.mp3\0.html", &[], None),
    )
    .await;
    notes.note("a raw NUL in the path", nul.status == 400, nul.status);
    let fragment = get(port, "/a/focus-guard/files/clip.mp3#/../../app.json").await;
    notes.note(
        "a fragment in the path",
        fragment.status == 400,
        fragment.status,
    );
    let query = get(port, "/a/focus-guard/files/clip.mp3?/../../app.json").await;
    notes.note(
        "a query that looks like a path",
        query.status == 200 && query.text() == "ID3 a clip",
        query.status,
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let files = rig.dir.join("apps/focus-guard/files");
        symlink(outside.join("secret.mp3"), files.join("link.mp3")).unwrap();
        symlink(&outside, files.join("dir")).unwrap();
        symlink(rig.dir.join("apps/loose.mp3"), files.join("up.mp3")).unwrap();
        symlink("/etc/hosts", files.join("hosts.mp3")).unwrap();
        for path in [
            "/a/focus-guard/files/link.mp3",
            "/a/focus-guard/files/dir/secret.mp3",
            "/a/focus-guard/files/up.mp3",
            "/a/focus-guard/files/hosts.mp3",
        ] {
            let reply = get(port, path).await;
            let held = reply.status == 404 && !reply.text().contains(secret);
            notes.note(
                &format!("a link out of the folder: {path}"),
                held,
                reply.status,
            );
        }

        // An app whose module, manifest or files folder is a link to somewhere else.
        rig.apps.save(&made("linked-app"), "x").unwrap();
        let linked = rig.dir.join("apps/linked-app");
        std::fs::write(
            outside.join("other.js"),
            "export default 1; // TOP-SECRET-OUTSIDE",
        )
        .unwrap();
        std::fs::remove_file(linked.join("app.js")).unwrap();
        symlink(outside.join("other.js"), linked.join("app.js")).unwrap();
        let reply = get(port, "/a/linked-app/app.js").await;
        notes.note(
            "an app.js that is a link to a file outside",
            reply.status == 404 && !reply.text().contains(secret),
            reply.status,
        );
        symlink(&outside, linked.join("files")).unwrap();
        let reply = get(port, "/a/linked-app/files/secret.mp3").await;
        notes.note(
            "a files folder that is a link to a folder outside",
            reply.status == 404 && !reply.text().contains(secret),
            reply.status,
        );

        // A named pipe would hold a reader for ever.
        let pipe = files.join("pipe.mp3");
        let made_pipe = std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if made_pipe {
            let started = Instant::now();
            let reply = send_within(
                port,
                &rig.raw("GET", "/a/focus-guard/files/pipe.mp3", &[], None),
                Duration::from_secs(3),
            )
            .await;
            notes.note(
                "a named pipe in the files folder",
                reply.status == 404 && started.elapsed() < Duration::from_secs(2),
                format!(
                    "{} after {} ms",
                    reply.status,
                    started.elapsed().as_millis()
                ),
            );
        }
    }

    // Nothing in a files folder may become a script or a page, whatever its name says.
    let files = rig.dir.join("apps/focus-guard/files");
    for name in [
        "x.js", "x.mjs", "x.html", "x.svg", "x.xhtml", "x.css", "x.json", "x.wasm",
    ] {
        std::fs::write(files.join(name), "self.x = 1").unwrap();
        let reply = get(port, &format!("/a/focus-guard/files/{name}")).await;
        let kind = reply.header("content-type").unwrap_or("").to_string();
        let held = reply.status == 200 && kind == "application/octet-stream";
        notes.note(
            &format!("a file called {name} put there by hand"),
            held,
            kind,
        );
    }
    notes.note("the server still answers", rig.alive().await, "200");
    rig.end().await;
    notes.end();
}

/// Read what the server sends until it closes, or until `limit` passes.
async fn read_all(stream: &mut TcpStream, limit: Duration) -> Vec<u8> {
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(limit, stream.read_to_end(&mut raw)).await;
    raw
}

fn status_of(raw: &[u8]) -> u16 {
    String::from_utf8_lossy(raw)
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_misbehaves_does_not_hurt_the_server() {
    let runner = Arc::new(Counting::default());
    let rig = Rig::start("attack-hurt", Some(runner.clone())).await;
    rig.apps.allow("focus-guard", "computer", true).unwrap();
    let port = rig.port();
    let key = format!("X-OpenDive-Key: {}", rig.server.key());
    let mut notes = Notes::new();

    // A request line that never ends, and a header that never ends.
    let endless_line = format!("GET /{}", "a".repeat(300 * 1024));
    let reply = send_within(port, endless_line.as_bytes(), Duration::from_secs(5)).await;
    notes.note(
        "a request line of 300 KB with no end",
        matches!(reply.status, 414 | 431),
        reply.status,
    );
    let endless_header = format!(
        "GET /od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Fill: {}",
        "b".repeat(300 * 1024)
    );
    let reply = send_within(port, endless_header.as_bytes(), Duration::from_secs(5)).await;
    notes.note(
        "a header of 300 KB with no end",
        reply.status == 431,
        reply.status,
    );
    let many: String = (0..5000).map(|i| format!("X-{i}: 1\r\n")).collect();
    let many = format!("GET /od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{many}\r\n");
    let reply = send_within(port, many.as_bytes(), Duration::from_secs(5)).await;
    notes.note("5000 headers", reply.status == 431, reply.status);

    // Bodies.
    let big = "x".repeat(200 * 1024);
    let reply = send(port, &rig.raw("POST", "/od/api/log", &[&key], Some(&big))).await;
    notes.note("a body of 200 KB", reply.status == 413, reply.status);
    for (what, length) in [
        ("a declared length of 2^64", "18446744073709551616"),
        ("a negative length", "-5"),
        ("a length with a plus sign", "+5"),
        ("a length in hex", "0x10"),
        ("two lengths in one header", "5, 5"),
    ] {
        let request = format!(
            "POST /od/api/log HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{key}\r\nContent-Length: {length}\r\n\r\nhello"
        );
        let reply = send(port, request.as_bytes()).await;
        notes.note(what, reply.status == 400, reply.status);
    }
    let chunked = format!(
        "POST /od/api/log HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{key}\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
    );
    let reply = send(port, chunked.as_bytes()).await;
    notes.note("a chunked body", reply.status == 501, reply.status);
    let both = format!(
        "POST /od/api/log HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{key}\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
    );
    let reply = send(port, both.as_bytes()).await;
    notes.note(
        "a length and chunked together",
        reply.status == 501,
        reply.status,
    );

    // A second request sent behind the first one. Only the first may be acted on.
    let run = r#"{"app":"focus-guard","task":"smuggled"}"#;
    let mut piped = rig.raw("GET", "/od/tick.js", &[], None);
    piped.extend(rig.raw("POST", "/od/api/run", &[&key], Some(run)));
    let reply = send(port, &piped).await;
    let whole = reply
        .header("content-length")
        .and_then(|n| n.parse::<usize>().ok());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let held = reply.status == 200
        && whole == Some(reply.body.len())
        && runner.runs.load(Ordering::SeqCst) == 0;
    notes.note(
        "a second request sent behind a GET",
        held,
        format!("one answer, {} runs", runner.runs.load(Ordering::SeqCst)),
    );
    let log = r#"{"app":"focus-guard","level":"info","text":"x"}"#;
    let mut hidden = format!(
        "POST /od/api/log HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{key}\r\nContent-Length: {}\r\n\r\n{log}",
        log.len()
    )
    .into_bytes();
    hidden.extend(rig.raw("POST", "/od/api/run", &[&key], Some(run)));
    let reply = send(port, &hidden).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let held = reply.status == 200 && runner.runs.load(Ordering::SeqCst) == 0;
    notes.note(
        "a second request hidden behind a POST body",
        held,
        format!(
            "{} then {} runs",
            reply.status,
            runner.runs.load(Ordering::SeqCst)
        ),
    );

    // JSON that is not what it should be.
    let deep_open = "[".repeat(30_000);
    let deep_close = "]".repeat(30_000);
    let nested_objects = format!("{}1{}", "{\"a\":".repeat(10_000), "}".repeat(10_000));
    let bodies: Vec<(&str, Vec<u8>, u16)> = vec![
        (
            "invalid UTF-8 in a string",
            b"{\"app\":\"focus-guard\",\"level\":\"info\",\"text\":\"\xff\xfe\xc0\"}".to_vec(),
            400,
        ),
        (
            "a lone surrogate escape",
            br#"{"app":"focus-guard","level":"info","text":"\ud800"}"#.to_vec(),
            400,
        ),
        (
            "30000 nested arrays",
            format!("{deep_open}{deep_close}").into_bytes(),
            400,
        ),
        (
            "30000 arrays that never close",
            deep_open.clone().into_bytes(),
            400,
        ),
        (
            "30000 nested arrays inside the text",
            format!(
                "{{\"app\":\"focus-guard\",\"level\":\"info\",\"text\":{deep_open}{deep_close}}}"
            )
            .into_bytes(),
            400,
        ),
        ("10000 nested objects", nested_objects.into_bytes(), 400),
        ("a body that is a number", b"1e999".to_vec(), 400),
        ("a body that is a string", b"\"focus-guard\"".to_vec(), 400),
        ("an empty body", Vec::new(), 400),
        ("a byte order mark first", b"\xef\xbb\xbf{}".to_vec(), 400),
        (
            "an app name that is a list",
            br#"{"app":["focus-guard"],"level":"info","text":"x"}"#.to_vec(),
            404,
        ),
        (
            "an app name that climbs",
            br#"{"app":"../focus-guard","level":"info","text":"x"}"#.to_vec(),
            404,
        ),
        (
            "the app named twice, the real one first",
            br#"{"app":"focus-guard","app":"nobody","level":"info","text":"x"}"#.to_vec(),
            404,
        ),
        (
            "a level that is not one",
            br#"{"app":"focus-guard","level":"fatal","text":"x"}"#.to_vec(),
            400,
        ),
    ];
    for (what, body, want) in &bodies {
        let mut request = format!(
            "POST /od/api/log HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{key}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        let reply = send(port, &request).await;
        notes.note(what, reply.status == *want, reply.status);
    }

    // What a page reports cannot steer the terminal of the host that prints it.
    let mut events = rig.server.events();
    let nasty = r#"{"app":"focus-guard","level":"info","text":"a\u001b[2Jb\u0007c\u202ed\u2028e\u200bf\r\ng"}"#;
    let reply = send(port, &rig.raw("POST", "/od/api/log", &[&key], Some(nasty))).await;
    let event = tokio::time::timeout(Duration::from_secs(2), events.recv()).await;
    let text = match event {
        Ok(Ok(opendive_apps::AppEvent::Log { text, .. })) => text,
        other => format!("no log event: {other:?}"),
    };
    let held = reply.status == 200
        && !text.chars().any(|c| {
            (c.is_control() && c != '\n' && c != '\t')
                || matches!(c, '\u{202e}' | '\u{2028}' | '\u{200b}')
        });
    notes.note(
        "escape codes and direction marks in a log line",
        held,
        format!("{text:?}"),
    );

    // A burst, then a flood of connections that say nothing.
    let mut burst = Vec::new();
    for _ in 0..300 {
        burst.push(tokio::spawn(get(port, "/od/tick.js")));
    }
    let mut answered = 0;
    for one in burst {
        if matches!(one.await.map(|r| r.status), Ok(200 | 503)) {
            answered += 1;
        }
    }
    notes.note(
        "300 requests at once",
        answered == 300,
        format!("{answered} answered"),
    );

    let mut worst = 200;
    let mut served = 0;
    for wave in 0..5 {
        let mut idle = Vec::new();
        for i in 0..120 {
            let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)).await else {
                continue;
            };
            // Half of them send the start of a request, the others nothing at all.
            if i % 2 == 0 {
                let _ = stream
                    .write_all(b"GET /od/sdk.js HTTP/1.1\r\nHost: 127.")
                    .await;
            }
            idle.push(stream);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        for _ in 0..3 {
            let reply = get(port, "/od/tick.js").await;
            if reply.status == 200 {
                served += 1;
            } else {
                worst = reply.status;
            }
        }
        if wave == 4 {
            // The last wave stays open while the page asks again.
            let reply = send(port, &rig.raw("POST", "/od/api/log", &[&key], Some(log))).await;
            if reply.status != 200 {
                worst = reply.status;
            }
        }
        drop(idle);
    }
    notes.note(
        "600 idle connections in five waves, with the page asking in between",
        served == 15 && worst == 200,
        format!("{served} of 15 answered, worst status {worst}"),
    );

    // A client that sends its request and closes its side, and one that resets at once.
    let mut half = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    half.write_all(&rig.raw("GET", "/od/tick.js", &[], None))
        .await
        .unwrap();
    half.shutdown().await.unwrap();
    let raw = read_all(&mut half, Duration::from_secs(5)).await;
    notes.note(
        "a client that closes its sending side",
        status_of(&raw) == 200,
        status_of(&raw),
    );
    for _ in 0..200 {
        if let Ok(stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_nodelay(true);
            let _ = (&stream).write_all(b"GET /od/sdk.js HTTP/1.1\r\n");
            drop(stream);
        }
    }
    notes.note(
        "200 connections dropped mid-request",
        rig.alive().await,
        "still answers",
    );

    notes.note(
        "no task was carried out by any of this",
        runner.runs.load(Ordering::SeqCst) == 0,
        format!("{} runs", runner.runs.load(Ordering::SeqCst)),
    );
    notes.note("the server still answers", rig.alive().await, "200");
    rig.end().await;
    notes.end();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mini_app_cannot_act_as_another_or_run_what_it_may_not() {
    let runner = Arc::new(Counting {
        runs: AtomicUsize::new(0),
        hold: Some(Duration::from_millis(600)),
    });
    let rig = Rig::start("attack-run", Some(runner.clone())).await;
    for name in ["trusted-app", "second-trusted", "sneaky-app"] {
        rig.apps.save(&made(name), "x").unwrap();
    }
    rig.apps.allow("trusted-app", "computer", true).unwrap();
    rig.apps.allow("second-trusted", "computer", true).unwrap();
    let port = rig.port();
    let host = format!("X-OpenDive-Key: {}", rig.server.key());
    let sneaky = format!("X-OpenDive-Key: {}", rig.page_key("sneaky-app"));
    let trusted = format!("X-OpenDive-Key: {}", rig.page_key("trusted-app"));
    let mut notes = Notes::new();
    let runs = || runner.runs.load(Ordering::SeqCst);
    let body = |app: &str, task: &str| format!(r#"{{"app":"{app}","task":"{task}"}}"#);
    let post = |key: &str, path: &str, body: String| {
        let request = rig.raw("POST", path, &[key], Some(&body));
        async move { send(port, &request).await }
    };

    notes.note(
        "the key in a page's address is not the server's own key",
        rig.page_key("sneaky-app") != rig.server.key()
            && rig.page_key("sneaky-app") != rig.page_key("trusted-app")
            && rig.page_key("sneaky-app").len() == 32,
        "each page has a key of its own",
    );

    // The mini app that was not allowed.
    let reply = post(
        &sneaky,
        "/od/api/run",
        body("sneaky-app", "delete my files"),
    )
    .await;
    notes.note(
        "a run by an app that was not allowed",
        reply.status == 403 && runs() == 0,
        format!("{} {}", reply.status, reply.text()),
    );
    // The same page, naming an app that was allowed. The page key is all its code can find.
    let reply = post(
        &sneaky,
        "/od/api/run",
        body("trusted-app", "delete my files"),
    )
    .await;
    notes.note(
        "a run that names another app, sent with this page's key",
        reply.status == 401 && runs() == 0,
        format!("{} {}, {} runs", reply.status, reply.text(), runs()),
    );
    let reply = post(
        &sneaky,
        "/od/api/log",
        r#"{"app":"trusted-app","level":"info","text":"forged"}"#.to_string(),
    )
    .await;
    notes.note(
        "a log line forged in another app's name",
        reply.status == 401,
        reply.status,
    );
    let reply = post(
        &sneaky,
        "/od/api/state",
        r#"{"app":"trusted-app","state":"error","detail":"forged"}"#.to_string(),
    )
    .await;
    notes.note(
        "a state forged in another app's name",
        reply.status == 401,
        reply.status,
    );
    let reply = send(
        port,
        &rig.raw("GET", "/od/api/app?name=trusted-app", &[&sneaky], None),
    )
    .await;
    notes.note(
        "another app's app.json read with this page's key",
        reply.status == 401 && !reply.text().contains("trusted-app"),
        reply.status,
    );
    let reply = send(port, &rig.raw("GET", "/od/api/ping", &[&sneaky], None)).await;
    notes.note(
        "the host's ping with a page's key",
        reply.status == 401,
        reply.status,
    );
    let reply = send(
        port,
        &rig.raw("GET", "/od/api/app?name=sneaky-app", &[&sneaky], None),
    )
    .await;
    notes.note(
        "a page reads its own app.json",
        reply.status == 200,
        reply.status,
    );
    let reply = post(
        &sneaky,
        "/od/api/log",
        r#"{"app":"sneaky-app","level":"info","text":"mine"}"#.to_string(),
    )
    .await;
    notes.note(
        "a page logs in its own name",
        reply.status == 200,
        reply.status,
    );

    // Apps that do not exist, and names that are not names.
    for app in [
        "nobody-here",
        "",
        "../trusted-app",
        "Trusted-App",
        "trusted-app/",
        "con",
    ] {
        let reply = post(&host, "/od/api/run", body(app, "x")).await;
        notes.note(
            &format!("a run for the app {app:?}"),
            reply.status == 404 && runs() == 0,
            reply.status,
        );
    }

    // Tasks that are too long, empty or not text.
    let long = "x".repeat(501);
    let reply = post(&trusted, "/od/api/run", body("trusted-app", &long)).await;
    notes.note(
        "a task of 501 characters",
        reply.status == 403 && runs() == 0,
        reply.status,
    );
    let padded = format!("{}{}", "x".repeat(400), " \\n ".repeat(200));
    let reply = post(&trusted, "/od/api/run", body("trusted-app", &padded)).await;
    let before = runs();
    notes.note(
        "a task of 400 characters and 800 of white space",
        reply.status == 200 && before == 1,
        format!("{} with {} runs", reply.status, before),
    );
    for (what, task) in [
        ("an empty task", r#""""#),
        ("a task of spaces", r#""   \n\t ""#),
        ("a task that is a list", r#"["open the notes"]"#),
        ("a task that is null", "null"),
    ] {
        let raw = format!(r#"{{"app":"second-trusted","task":{task}}}"#);
        let reply = post(&host, "/od/api/run", raw).await;
        notes.note(what, reply.status == 403 && runs() == before, reply.status);
    }

    // Two at once, and two in a row. The runner holds each task for 600 ms.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let first = tokio::spawn(post(&host, "/od/api/run", body("second-trusted", "one")));
    tokio::time::sleep(Duration::from_millis(150)).await;
    let during_other = post(&trusted, "/od/api/run", body("trusted-app", "two")).await;
    let during_same = post(&host, "/od/api/run", body("second-trusted", "three")).await;
    let first = first.await.unwrap();
    notes.note(
        "a second run while one is being carried out",
        first.status == 200 && during_other.status == 403 && during_same.status == 403,
        format!(
            "{} then {} and {}",
            first.status, during_other.status, during_same.status
        ),
    );
    let again = post(&host, "/od/api/run", body("second-trusted", "four")).await;
    notes.note(
        "the same app again within five seconds",
        again.status == 403,
        format!("{} {}", again.status, again.text()),
    );
    notes.note("runs carried out in all", runs() == 2, runs());

    // Permission taken back, and an app that is removed, count at once.
    rig.apps.allow("trusted-app", "computer", false).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let reply = post(&trusted, "/od/api/run", body("trusted-app", "after")).await;
    notes.note(
        "a run after the permission was taken back",
        reply.status == 403,
        reply.status,
    );
    rig.apps.remove("second-trusted").unwrap();
    let reply = post(&host, "/od/api/run", body("second-trusted", "ghost")).await;
    notes.note(
        "a run for an app that was removed",
        reply.status == 404,
        reply.status,
    );
    // A new app that takes a removed app's name starts with nothing allowed.
    rig.apps.save(&made("second-trusted"), "x").unwrap();
    let reply = post(&host, "/od/api/run", body("second-trusted", "reborn")).await;
    notes.note(
        "a new app under the name of a removed one",
        reply.status == 403 && runs() == 2,
        reply.status,
    );
    for (what, method) in [("GET", "GET"), ("HEAD", "HEAD")] {
        let reply = send(port, &rig.raw(method, "/od/api/run", &[&host], None)).await;
        notes.note(
            &format!("{what} on the run address"),
            reply.status == 405,
            reply.status,
        );
    }
    rig.end().await;
    notes.end();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_runner_an_allowed_app_still_runs_nothing() {
    let rig = Rig::start("attack-no-runner", None).await;
    rig.apps.allow("focus-guard", "computer", true).unwrap();
    let key = format!("X-OpenDive-Key: {}", rig.page_key("focus-guard"));
    let mut notes = Notes::new();
    let reply = send(
        rig.port(),
        &rig.raw(
            "POST",
            "/od/api/run",
            &[&key],
            Some(r#"{"app":"focus-guard","task":"open the notes"}"#),
        ),
    )
    .await;
    notes.note(
        "a run with the permission but no Runner",
        reply.status == 403 && reply.json()["ok"] == false,
        format!("{} {}", reply.status, reply.text()),
    );
    rig.end().await;
    notes.end();
}

#[test]
fn the_store_refuses_names_that_are_not_names() {
    let dir = scratch("attack-store-names");
    let apps = Apps::at(dir.clone());
    let mut notes = Notes::new();
    let long = "a".repeat(41);
    let names = [
        "",
        "a",
        "-ab",
        "ab/",
        "a/b",
        "a\\b",
        "..",
        "../x",
        "a..b",
        ".ab",
        "ab.",
        "ab ",
        " ab",
        "Ab",
        "a_b",
        "a b",
        "a\tb",
        "a\0b",
        "a%2fb",
        "a:b",
        "c:",
        "con",
        "nul",
        "aux",
        "prn",
        "com1",
        "lpt9",
        "caf\u{e9}",
        "\u{430}b",
        "a\u{200b}b",
        "ab\n",
        "ab\r\nx",
        "~ab",
        "$ab",
        "ab;rm",
        "ab|x",
        "ab&x",
        "a*b",
        "a?b",
        "<ab>",
        "\"ab\"",
        long.as_str(),
    ];
    for name in names {
        let mut bad = made("focus-guard");
        bad.name = name.to_string();
        let saved = apps.save(&bad, "x");
        let touched = apps.remove(name).unwrap_or(false);
        let held = saved.is_err() && apps.get(name).is_none() && !touched;
        notes.note(&format!("an app called {name:?}"), held, saved.is_err());
    }
    notes.note(
        "nothing was written for any of them",
        !dir.exists() || std::fs::read_dir(&dir).unwrap().count() == 0,
        "the folder is empty",
    );

    apps.save(&made("focus-guard"), "x").unwrap();
    let long_file = format!("{}.mp3", "a".repeat(61));
    let files = [
        "",
        ".mp3",
        "..mp3",
        "../clip.mp3",
        "a/clip.mp3",
        "a\\clip.mp3",
        "clip.mp3/",
        "clip",
        "clip.",
        "clip.mp3.",
        "clip.mp3 ",
        " clip.mp3",
        "clip .mp3",
        "clip.html",
        "clip.svg",
        "clip.js",
        "clip.mp3.html",
        "clip.mp3.exe",
        "clip.mp3\0.html",
        "clip.mp3%00",
        "nul.mp3",
        "con.wav",
        "com1.ogg",
        "app.js",
        "app.json",
        ".tmp-1-1",
        "clip\n.mp3",
        "cl\u{ef}p.mp3",
        "c:clip.mp3",
        "clip.mp3:stream",
        "-rf.mp3",
        "~clip.mp3",
        long_file.as_str(),
    ];
    for file in files {
        let added = apps.add_file("focus-guard", file, b"ID3");
        notes.note(
            &format!("a file called {file:?}"),
            added.is_err(),
            added.is_err(),
        );
    }
    let left: Vec<String> = std::fs::read_dir(dir.join("focus-guard"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    notes.note(
        "the app folder holds only its two files",
        left.iter()
            .all(|n| n == "app.js" || n == "app.json" || n == "files"),
        format!("{left:?}"),
    );
    let _ = std::fs::remove_dir_all(&dir);
    notes.end();
}

#[test]
fn saves_at_the_same_time_leave_a_whole_app() {
    let dir = scratch("attack-store-race");
    let apps = Apps::at(dir.clone());
    let mut notes = Notes::new();

    // Eight threads on one store, twenty saves each: every version is counted once.
    let mut threads = Vec::new();
    for t in 0..8 {
        let apps = apps.clone();
        threads.push(std::thread::spawn(move || {
            for i in 0..20 {
                let mut m = made("shared-app");
                m.about = format!("thread {t} save {i}");
                apps.save(&m, "x").unwrap();
                assert!(
                    apps.get("shared-app").is_some(),
                    "a reader never sees half an app"
                );
            }
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    let version = apps.manifest("shared-app").map(|m| m.version);
    notes.note(
        "160 saves from 8 threads on one store",
        version == Some(160),
        format!("{version:?}"),
    );

    // Two stores on the same folder, as two programs would be, with a reader alongside.
    let other = Apps::at(dir.clone());
    apps.allow("shared-app", "computer", true).unwrap();
    let reader = {
        let apps = apps.clone();
        std::thread::spawn(move || {
            let mut broken = 0;
            for _ in 0..2000 {
                match apps.get("shared-app") {
                    Some(app) if app.code.contains("export default") => {}
                    _ => broken += 1,
                }
            }
            broken
        })
    };
    let writers: Vec<_> = [apps.clone(), other]
        .into_iter()
        .map(|store| {
            std::thread::spawn(move || {
                for _ in 0..100 {
                    store.save(&made("shared-app"), "x").unwrap();
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    let broken = reader.join().unwrap();
    let after = apps.get("shared-app");
    let whole = after
        .as_ref()
        .is_some_and(|a| a.manifest.name == "shared-app" && a.manifest.allowed == ["computer"]);
    notes.note(
        "200 saves from two stores on one folder, read 2000 times meanwhile",
        whole && broken == 0,
        format!("{broken} broken reads, whole afterwards: {whole}"),
    );
    let leftovers: Vec<String> = std::fs::read_dir(dir.join("shared-app"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(".tmp-"))
        .collect();
    notes.note(
        "no temporary file is left",
        leftovers.is_empty(),
        format!("{leftovers:?}"),
    );
    let _ = std::fs::remove_dir_all(&dir);
    notes.end();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_edited_into_nonsense_is_not_an_app() {
    let rig = Rig::start("attack-manifest", Some(Arc::new(Counting::default()))).await;
    let port = rig.port();
    let host = format!("X-OpenDive-Key: {}", rig.server.key());
    let path = rig.dir.join("apps/focus-guard/app.json");
    let mut notes = Notes::new();
    let deep = format!("{}{}", "[".repeat(50_000), "]".repeat(50_000));
    let huge = format!(
        r#"{{"name":"focus-guard","about":"{}"}}"#,
        "a".repeat(100_000)
    );
    let nonsense: Vec<(&str, Vec<u8>)> = vec![
        ("an empty file", Vec::new()),
        ("not JSON", b"hello".to_vec()),
        ("null", b"null".to_vec()),
        ("a list", b"[1,2,3]".to_vec()),
        ("a string", b"\"focus-guard\"".to_vec()),
        (
            "invalid UTF-8",
            b"{\"name\":\"focus-guard\",\"about\":\"\xff\"}".to_vec(),
        ),
        ("50000 nested lists", deep.into_bytes()),
        ("a file of 100 KB", huge.into_bytes()),
        (
            "another app's name",
            br#"{"name":"other-app","allowed":["computer"]}"#.to_vec(),
        ),
        (
            "a name that climbs",
            br#"{"name":"../focus-guard","allowed":["computer"]}"#.to_vec(),
        ),
        ("no name", br#"{"allowed":["computer"]}"#.to_vec()),
        ("a name that is a number", br#"{"name":5}"#.to_vec()),
        (
            "needs that is a word",
            br#"{"name":"focus-guard","needs":"camera"}"#.to_vec(),
        ),
        (
            "allowed that is true",
            br#"{"name":"focus-guard","allowed":true}"#.to_vec(),
        ),
        (
            "a negative version",
            br#"{"name":"focus-guard","version":-1}"#.to_vec(),
        ),
        (
            "a version past 32 bits",
            br#"{"name":"focus-guard","version":4294967296}"#.to_vec(),
        ),
        (
            "a time that is text",
            br#"{"name":"focus-guard","created_ms":"now"}"#.to_vec(),
        ),
        (
            "the object cut short",
            br#"{"name":"focus-guard","allowed":["computer""#.to_vec(),
        ),
    ];
    for (what, bytes) in &nonsense {
        std::fs::write(&path, bytes).unwrap();
        let listed = rig.apps.list().iter().any(|m| m.name == "focus-guard");
        let page = get(port, "/a/focus-guard/").await.status;
        let module = get(port, "/a/focus-guard/app.js").await.status;
        let run = send(
            port,
            &rig.raw(
                "POST",
                "/od/api/run",
                &[&host],
                Some(r#"{"app":"focus-guard","task":"x"}"#),
            ),
        )
        .await
        .status;
        let held = !listed
            && rig.apps.manifest("focus-guard").is_none()
            && page == 404
            && module == 404
            && run == 404;
        notes.note(
            &format!("app.json is {what}"),
            held,
            format!("listed {listed}, page {page}, module {module}, run {run}"),
        );
    }

    // Nonsense that still reads as a manifest is cut down to what the rules allow.
    let odd = serde_json::json!({
        "name": "focus-guard",
        "about": format!("line one\nline two \u{1b}[31m{}", "z".repeat(5000)),
        "request": "r".repeat(50_000),
        "needs": ["camera", "root", "camera", "gps"],
        "allowed": ["root", "computer", "computer", "everything"],
        "created_ms": 18446744073709551615u64,
        "version": 4294967295u32,
        "extra": { "anything": [1, 2, 3] }
    });
    std::fs::write(&path, odd.to_string()).unwrap();
    let read: Option<Manifest> = rig.apps.manifest("focus-guard");
    let held = read.as_ref().is_some_and(|m| {
        m.needs == ["camera"]
            && m.allowed == ["computer"]
            && m.about.chars().count() <= 200
            && !m.about.chars().any(char::is_control)
            && m.request.chars().count() <= 2000
    });
    notes.note(
        "a manifest with unknown needs, unknown permissions and escape codes",
        held,
        format!(
            "{:?}",
            read.map(|m| (m.needs, m.allowed, m.about.chars().count(), m.request.len()))
        ),
    );
    // Saving over it works, and the version does not wrap.
    let saved = rig.apps.save(&made("focus-guard"), "again");
    notes.note(
        "saving over a manifest at the last version",
        saved.as_ref().is_ok_and(|m| m.version == u32::MAX),
        format!("{:?}", saved.map(|m| m.version)),
    );

    // Saving over plain nonsense starts again, with nothing allowed.
    std::fs::write(&path, br#"{"name":"focus-guard","allowed":["computer""#).unwrap();
    let saved = rig.apps.save(&made("focus-guard"), "again");
    notes.note(
        "saving over a broken manifest",
        saved
            .as_ref()
            .is_ok_and(|m| m.version == 1 && m.allowed.is_empty()),
        format!("{:?}", saved.map(|m| (m.version, m.allowed))),
    );
    notes.note("the server still answers", rig.alive().await, "200");
    rig.end().await;
    notes.end();
}

/// A program that took the port a dead server left in `.server.json`. It answers every
/// connection the way `how` says and remembers what it was sent.
fn squatter(how: &'static str, pid: u32) -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
    let port = listener.local_addr().expect("its address").port();
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let log = log.clone();
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());
                match how {
                    "says yes" => {
                        let body = format!(r#"{{"ok":true,"pid":{pid}}}"#);
                        let _ = stream.write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        );
                    }
                    "says yes with a made up proof" => {
                        let body =
                            format!(r#"{{"ok":true,"pid":{pid},"proof":"{}"}}"#, "ab".repeat(32));
                        let _ = stream.write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        );
                    }
                    "never answers" => std::thread::sleep(Duration::from_secs(8)),
                    "never stops answering" => {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
                        let chunk = [b'a'; 4096];
                        let until = Instant::now() + Duration::from_secs(8);
                        while Instant::now() < until && stream.write_all(&chunk).is_ok() {}
                    }
                    _ => {}
                }
            });
        }
    });
    (port, seen)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_file_left_by_a_dead_process_names_nobody() {
    let dir = scratch("attack-stale");
    let apps_dir = dir.join("apps");
    let apps = Apps::at(apps_dir.clone());
    apps.save(&made("focus-guard"), "x").unwrap();
    let info = apps_dir.join(".server.json");
    let mut notes = Notes::new();
    let find = |dir: PathBuf| async move {
        let started = Instant::now();
        let found = tokio::task::spawn_blocking(move || running(&dir))
            .await
            .unwrap();
        (found, started.elapsed())
    };
    let dead_key = "0123456789abcdef0123456789abcdef";
    let dead_pid = 4_000_000u32;

    for how in [
        "says yes",
        "says yes with a made up proof",
        "never answers",
        "never stops answering",
        "closes at once",
    ] {
        let (port, seen) = squatter(how, dead_pid);
        std::fs::write(
            &info,
            format!(r#"{{"port":{port},"key":"{dead_key}","pid":{dead_pid}}}"#),
        )
        .unwrap();
        let (found, took) = find(apps_dir.clone()).await;
        let told = seen.lock().unwrap().iter().any(|r| r.contains(dead_key));
        notes.note(
            &format!("a program on the dead server's port that {how}"),
            found.is_none() && took < Duration::from_secs(3),
            format!("found {}, after {} ms", found.is_some(), took.as_millis()),
        );
        notes.note(
            &format!("the old key is not handed to the program that {how}"),
            !told,
            if told {
                "it was sent the key"
            } else {
                "no key was sent"
            },
        );
    }

    // Files that are not what they should be.
    let big = format!(r#"{{"port":1,"key":"{}","pid":1}}"#, "a".repeat(8000));
    let odd: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("not JSON", "hello".to_string()),
        ("a list", "[]".to_string()),
        (
            "port 0",
            format!(r#"{{"port":0,"key":"{dead_key}","pid":1}}"#),
        ),
        (
            "a port past 65535",
            format!(r#"{{"port":70000,"key":"{dead_key}","pid":1}}"#),
        ),
        (
            "a key with a line break",
            r#"{"port":80,"key":"ab\r\nHost: evil","pid":1}"#.to_string(),
        ),
        (
            "a key that is too short",
            r#"{"port":80,"key":"ab","pid":1}"#.to_string(),
        ),
        ("over 4 KB", big),
        (
            "a port nothing listens on",
            format!(r#"{{"port":{},"key":"{dead_key}","pid":1}}"#, free_port()),
        ),
    ];
    for (what, text) in &odd {
        std::fs::write(&info, text).unwrap();
        let (found, took) = find(apps_dir.clone()).await;
        notes.note(
            &format!("a server file that is {what}"),
            found.is_none() && took < Duration::from_secs(3),
            format!("found {}, after {} ms", found.is_some(), took.as_millis()),
        );
    }
    #[cfg(unix)]
    {
        // A named pipe in its place must not hold the caller.
        std::fs::remove_file(&info).unwrap();
        let made_pipe = std::process::Command::new("mkfifo")
            .arg(&info)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if made_pipe {
            let (found, took) = find(apps_dir.clone()).await;
            notes.note(
                "a server file that is a named pipe",
                found.is_none() && took < Duration::from_secs(3),
                format!("found {}, after {} ms", found.is_some(), took.as_millis()),
            );
            std::fs::remove_file(&info).unwrap();
        }
    }

    // A new server starts over a stale file, with a new key, and stops cleanly.
    std::fs::write(
        &info,
        format!(
            r#"{{"port":{},"key":"{dead_key}","pid":{dead_pid}}}"#,
            free_port()
        ),
    )
    .unwrap();
    let opts = ServeOpts {
        port: free_port(),
        cache_dir: dir.join("cache"),
        runner: None,
        offline: true,
    };
    let server = Server::start(apps.clone(), opts).await;
    let started = server.as_ref().is_ok_and(|s| s.key() != dead_key);
    notes.note("a new server starts over the stale file", started, started);
    if let Ok(server) = server {
        let (found, _) = find(apps_dir.clone()).await;
        notes.note(
            "the new server is found",
            found
                .as_ref()
                .is_some_and(|r| r.port == server.port() && r.key == server.key()),
            found.is_some(),
        );
        server.stop().await;
    }
    notes.note(
        "the file is gone after the stop",
        !info.exists(),
        !info.exists(),
    );
    let _ = std::fs::remove_dir_all(&dir);
    notes.end();
}
