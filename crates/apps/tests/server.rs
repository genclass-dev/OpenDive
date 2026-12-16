// The server over real sockets on 127.0.0.1, through its public surface: every route, the Host
// rule, the key rule, attempts to climb out of a folder, the rules for running tasks, the
// limits, and `.server.json`. The vendor cache is offline here, so nothing goes out; fetching
// is tested inside the crate against a local stand-in for the package host.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::{call, free_port, get, scratch, send, send_within, Reply};
use opendive_apps::{
    running, url_for, AppEvent, Apps, Made, Runner, ServeOpts, Server, CONTENT_SECURITY_POLICY,
};
use tokio::sync::Notify;

const CODE: &str = "// name: focus-guard\n// about: Says \"Do your work\" when you look away\n// needs: camera sound\nexport default async function (od) {\n  od.status(\"watching\");\n}\n";

fn save(apps: &Apps, name: &str) {
    let made = Made {
        name: name.to_string(),
        about: "Says \"Do your work\" when you look away".to_string(),
        needs: vec!["camera".to_string(), "sound".to_string()],
        code: CODE.replace("focus-guard", name),
    };
    apps.save(&made, "look at my camera").unwrap();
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
        save(&apps, "focus-guard");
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

    fn key(&self) -> Vec<String> {
        vec![format!("X-OpenDive-Key: {}", self.server.key())]
    }

    async fn post(&self, path: &str, body: &str) -> Reply {
        call(
            self.port(),
            "POST",
            path,
            &self.key(),
            Some(body.as_bytes()),
        )
        .await
    }

    async fn end(self) {
        self.server.stop().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The headers every answer must have, and the ones it must never have.
fn check_safety(reply: &Reply, what: &str) {
    assert_eq!(
        reply.header("content-security-policy"),
        Some(CONTENT_SECURITY_POLICY),
        "{what}: the policy"
    );
    assert_eq!(
        reply.header("x-content-type-options"),
        Some("nosniff"),
        "{what}"
    );
    assert_eq!(
        reply.header("cross-origin-resource-policy"),
        Some("same-origin"),
        "{what}"
    );
    assert!(
        reply.header("content-type").is_some(),
        "{what}: a content type"
    );
    assert!(
        reply
            .headers
            .iter()
            .all(|(n, _)| !n.starts_with("access-control-")),
        "{what}: no Access-Control header, ever"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_page_and_the_scripts_are_served() {
    let rig = Rig::start("server-routes", None).await;
    let port = rig.port();

    // The page: the same built-in HTML for every app, under the contract's policy.
    let shell = get(port, "/a/focus-guard/").await;
    assert_eq!(shell.status, 200);
    assert_eq!(
        shell.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        shell.header("content-security-policy"),
        Some("default-src 'self'; script-src 'self' 'wasm-unsafe-eval' blob:; worker-src 'self' blob:; connect-src 'self'; img-src 'self' data: blob:; media-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; font-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
    );
    assert_eq!(shell.text(), include_str!("../web/shell.html"));
    check_safety(&shell, "shell");
    let with_key = get(
        port,
        &format!("/a/focus-guard/?k={}&autostart=1", rig.server.key()),
    )
    .await;
    assert_eq!(with_key.status, 200);
    assert_eq!(with_key.body, shell.body);

    // Without the slash the page's relative addresses would break, so it is sent on.
    let bare = get(port, "/a/focus-guard?k=abc").await;
    assert_eq!(bare.status, 308);
    assert_eq!(bare.header("location"), Some("/a/focus-guard/?k=abc"));
    assert_eq!(
        get(port, "/a/focus-guard").await.header("location"),
        Some("/a/focus-guard/")
    );

    // The app's module, never cached.
    let module = get(port, "/a/focus-guard/app.js").await;
    assert_eq!(module.status, 200);
    assert_eq!(
        module.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(module.header("cache-control"), Some("no-store"));
    assert_eq!(module.text(), CODE);
    check_safety(&module, "app.js");

    // The SDK, the timer worker and the pinned table, as built in.
    for (path, kind, text) in [
        (
            "/od/sdk.js",
            "text/javascript; charset=utf-8",
            include_str!("../web/sdk.js"),
        ),
        (
            "/od/tick.js",
            "text/javascript; charset=utf-8",
            include_str!("../web/tick.js"),
        ),
        (
            "/od/vendor.json",
            "application/json; charset=utf-8",
            include_str!("../web/vendor.json"),
        ),
    ] {
        let reply = get(port, path).await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.header("content-type"), Some(kind), "{path}");
        assert_eq!(reply.text(), text, "{path}");
        check_safety(&reply, path);
    }

    // HEAD gives the headers without the body.
    let head = call(port, "HEAD", "/od/sdk.js", &[], None).await;
    assert_eq!(head.status, 200);
    assert_eq!(
        head.header("content-length"),
        Some(include_str!("../web/sdk.js").len().to_string().as_str())
    );
    assert!(head.body.is_empty());

    // What is not there.
    for path in [
        "/",
        "/a/",
        "/a/no-such-app/",
        "/a/no-such-app",
        "/a/no-such-app/app.js",
        "/a/focus-guard/app.json",
        "/a/focus-guard/other.js",
        "/od/",
        "/od/sdk.mjs",
        "/od/api",
        "/favicon.ico",
        "/.server.json",
        "/a/.server.json",
        "/a/.cache/",
    ] {
        let reply = get(port, path).await;
        assert_eq!(reply.status, 404, "{path}");
        check_safety(&reply, path);
    }
    // A write to a page address is not a thing.
    assert_eq!(
        call(port, "POST", "/a/focus-guard/", &[], Some(b"x"))
            .await
            .status,
        405
    );
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_apps_files_are_served_with_ranges() {
    let rig = Rig::start("server-files", None).await;
    let port = rig.port();
    let clip: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
    rig.apps
        .add_file("focus-guard", "do-your-work.mp3", &clip)
        .unwrap();

    let whole = get(port, "/a/focus-guard/files/do-your-work.mp3").await;
    assert_eq!(whole.status, 200);
    assert_eq!(whole.header("content-type"), Some("audio/mpeg"));
    assert_eq!(whole.header("accept-ranges"), Some("bytes"));
    assert_eq!(whole.body, clip);
    check_safety(&whole, "file");

    // Browsers ask for sound in pieces.
    let ranged = |range: &'static str| async move {
        call(
            port,
            "GET",
            "/a/focus-guard/files/do-your-work.mp3",
            &[format!("Range: {range}")],
            None,
        )
        .await
    };
    let first = ranged("bytes=0-1").await;
    assert_eq!(first.status, 206);
    assert_eq!(first.header("content-range"), Some("bytes 0-1/3000"));
    assert_eq!(first.body, &clip[0..2]);
    let tail = ranged("bytes=2990-").await;
    assert_eq!(tail.header("content-range"), Some("bytes 2990-2999/3000"));
    assert_eq!(tail.body, &clip[2990..]);
    let last = ranged("bytes=-5").await;
    assert_eq!(last.body, &clip[2995..]);
    let outside = ranged("bytes=3000-").await;
    assert_eq!(outside.status, 416);
    assert_eq!(outside.header("content-range"), Some("bytes */3000"));

    // A file put there by hand that is not sound is never a page or a script.
    std::fs::write(
        rig.apps.dir().join("focus-guard/files/page.html"),
        "<script>1</script>",
    )
    .unwrap();
    let page = get(port, "/a/focus-guard/files/page.html").await;
    assert_eq!(page.status, 200);
    assert_eq!(
        page.header("content-type"),
        Some("application/octet-stream")
    );
    check_safety(&page, "page.html");

    assert_eq!(
        get(port, "/a/focus-guard/files/missing.mp3").await.status,
        404
    );
    assert_eq!(get(port, "/a/focus-guard/files/").await.status, 404);
    assert_eq!(get(port, "/a/focus-guard/files").await.status, 404);
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_requests_named_for_this_server_are_answered() {
    let rig = Rig::start("server-host", None).await;
    let port = rig.port();
    let with_host = |host: String, path: &'static str| async move {
        let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        send(port, request.as_bytes()).await
    };

    assert_eq!(
        with_host(format!("127.0.0.1:{port}"), "/od/sdk.js")
            .await
            .status,
        200
    );
    assert_eq!(
        with_host(format!("localhost:{port}"), "/od/sdk.js")
            .await
            .status,
        200
    );

    // A website that points a name of its own at 127.0.0.1 gets nothing, on any route.
    let hosts = [
        "evil.example".to_string(),
        format!("evil.example:{port}"),
        format!("127.0.0.1.evil.example:{port}"),
        format!("localhost.evil.example:{port}"),
        "127.0.0.1".to_string(),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        format!("0.0.0.0:{port}"),
        format!("[::1]:{port}"),
    ];
    for host in hosts {
        for path in [
            "/a/focus-guard/",
            "/a/focus-guard/app.js",
            "/od/sdk.js",
            "/od/vendor.json",
        ] {
            let reply = with_host(host.clone(), path).await;
            assert_eq!(reply.status, 403, "{host} {path}");
            assert!(!reply.text().contains("export default"), "{host} {path}");
            check_safety(&reply, &host);
        }
        // Not even with the right key.
        let request = format!(
            "GET /od/api/app?name=focus-guard HTTP/1.1\r\nHost: {host}\r\nX-OpenDive-Key: {}\r\n\r\n",
            rig.server.key()
        );
        assert_eq!(
            send(port, request.as_bytes()).await.status,
            403,
            "{host} api"
        );
    }
    // No Host at all, and two of them.
    assert_eq!(
        send(port, b"GET /od/sdk.js HTTP/1.1\r\n\r\n").await.status,
        403
    );
    assert_eq!(
        send(port, b"GET /od/sdk.js HTTP/1.0\r\n\r\n").await.status,
        403
    );
    let twice =
        format!("GET /od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: evil.example\r\n\r\n");
    assert_eq!(send(port, twice.as_bytes()).await.status, 400);
    // The address in the request line does not stand in for the header.
    let absolute =
        format!("GET http://127.0.0.1:{port}/od/sdk.js HTTP/1.1\r\nHost: evil.example\r\n\r\n");
    assert_eq!(send(port, absolute.as_bytes()).await.status, 400);
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_starts_on_another_website_is_refused() {
    let rig = Rig::start("server-site", None).await;
    let port = rig.port();
    for site in ["cross-site", "same-site"] {
        for path in [
            "/a/focus-guard/?autostart=1",
            "/a/focus-guard/app.js",
            "/od/vendor/tasks-vision/vision_bundle.mjs",
        ] {
            let reply = call(
                port,
                "GET",
                path,
                &[format!("Sec-Fetch-Site: {site}")],
                None,
            )
            .await;
            assert_eq!(reply.status, 403, "{site} {path}");
        }
    }
    for site in ["same-origin", "none"] {
        let reply = call(
            port,
            "GET",
            "/a/focus-guard/",
            &[format!("Sec-Fetch-Site: {site}")],
            None,
        )
        .await;
        assert_eq!(reply.status, 200, "{site}");
    }
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_api_needs_the_key() {
    let rig = Rig::start("server-key", None).await;
    let port = rig.port();
    let key = rig.server.key().to_string();
    assert_eq!(key.len(), 32);

    let app = call(
        port,
        "GET",
        "/od/api/app?name=focus-guard",
        &rig.key(),
        None,
    )
    .await;
    assert_eq!(app.status, 200);
    assert_eq!(
        app.header("content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(app.header("cache-control"), Some("no-store"));
    let json = app.json();
    assert_eq!(json["name"], "focus-guard");
    assert_eq!(json["needs"], serde_json::json!(["camera", "sound"]));
    assert_eq!(json["allowed"], serde_json::json!([]));
    assert_eq!(json["version"], 1);
    assert_eq!(json["request"], "look at my camera");
    check_safety(&app, "api app");

    // Wrong, missing, shortened, lengthened, and in the wrong place.
    let mut flipped = key.clone().into_bytes();
    flipped[31] = if flipped[31] == b'0' { b'1' } else { b'0' };
    let wrong = [
        vec![],
        vec!["X-OpenDive-Key: ".to_string()],
        vec![format!(
            "X-OpenDive-Key: {}",
            String::from_utf8(flipped).unwrap()
        )],
        vec![format!("X-OpenDive-Key: {}", &key[..31])],
        vec![format!("X-OpenDive-Key: {key}0")],
        vec![format!(
            "X-OpenDive-Key: {}",
            key.to_uppercase()
                .replace(|c: char| c.is_ascii_digit(), "G")
        )],
        vec![format!("Authorization: Bearer {key}")],
        vec![format!("Cookie: k={key}")],
    ];
    for headers in &wrong {
        for (method, path, body) in [
            ("GET", "/od/api/app?name=focus-guard", None),
            ("GET", "/od/api/ping", None),
            (
                "POST",
                "/od/api/state",
                Some(br#"{"app":"focus-guard","state":"running"}"#.as_slice()),
            ),
            (
                "POST",
                "/od/api/log",
                Some(br#"{"app":"focus-guard","level":"info","text":"x"}"#.as_slice()),
            ),
            (
                "POST",
                "/od/api/run",
                Some(br#"{"app":"focus-guard","task":"x"}"#.as_slice()),
            ),
            ("GET", "/od/api/nothing", None),
        ] {
            let reply = call(port, method, path, headers, body).await;
            assert_eq!(reply.status, 401, "{headers:?} {method} {path}");
            assert_eq!(reply.json()["ok"], false);
            assert!(
                !reply.text().contains("focus-guard"),
                "nothing about the app leaks"
            );
            check_safety(&reply, path);
        }
    }
    // The key in the address is for the page to read; the server does not take it from there.
    let in_query = get(port, &format!("/od/api/app?name=focus-guard&k={key}")).await;
    assert_eq!(in_query.status, 401);

    // A browser asking on behalf of another site gets no permission to send the header.
    let preflight = call(
        port,
        "OPTIONS",
        "/od/api/run",
        &[
            "Origin: https://evil.example".to_string(),
            "Access-Control-Request-Method: POST".to_string(),
            "Access-Control-Request-Headers: x-opendive-key".to_string(),
        ],
        None,
    )
    .await;
    assert_eq!(preflight.status, 405);
    check_safety(&preflight, "preflight");

    // With the key: unknown names and addresses.
    assert_eq!(
        call(
            port,
            "GET",
            "/od/api/app?name=no-such-app",
            &rig.key(),
            None
        )
        .await
        .status,
        404
    );
    assert_eq!(
        call(
            port,
            "GET",
            "/od/api/app?name=../focus-guard",
            &rig.key(),
            None
        )
        .await
        .status,
        404
    );
    assert_eq!(
        call(port, "GET", "/od/api/app", &rig.key(), None)
            .await
            .status,
        404
    );
    assert_eq!(
        call(port, "GET", "/od/api/nothing", &rig.key(), None)
            .await
            .status,
        404
    );
    assert_eq!(
        call(port, "GET", "/od/api/state", &rig.key(), None)
            .await
            .status,
        405
    );
    assert_eq!(
        rig.post("/od/api/app?name=focus-guard", "{}").await.status,
        405
    );
    let ping = call(port, "GET", "/od/api/ping", &rig.key(), None).await;
    assert_eq!(
        ping.json(),
        serde_json::json!({ "ok": true, "pid": std::process::id() })
    );
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_page_reports_reaches_the_host() {
    let rig = Rig::start("server-events", None).await;
    let mut events = rig.server.events();
    let next = |events: &mut tokio::sync::broadcast::Receiver<AppEvent>| {
        let mut events = events.resubscribe();
        async move {
            tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .expect("an event arrives")
                .expect("the channel is open")
        }
    };

    let waiting = next(&mut events);
    let reply = rig
        .post(
            "/od/api/state",
            r#"{"app":"focus-guard","state":"running","detail":"camera on"}"#,
        )
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json(), serde_json::json!({ "ok": true }));
    assert_eq!(
        waiting.await,
        AppEvent::State {
            app: "focus-guard".into(),
            state: "running".into(),
            detail: "camera on".into()
        }
    );
    let _ = events.recv().await;

    let waiting = next(&mut events);
    let reply = rig
        .post(
            "/od/api/log",
            r#"{"app":"focus-guard","level":"warn","text":"say: Do your work\u001b[2J"}"#,
        )
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(
        waiting.await,
        AppEvent::Log {
            app: "focus-guard".into(),
            level: "warn".into(),
            text: "say: Do your work [2J".into()
        }
    );
    let _ = events.recv().await;

    // Detail may be left out; a long text is cut.
    let waiting = next(&mut events);
    assert_eq!(
        rig.post(
            "/od/api/state",
            r#"{"app":"focus-guard","state":"stopped"}"#
        )
        .await
        .status,
        200
    );
    assert_eq!(
        waiting.await,
        AppEvent::State {
            app: "focus-guard".into(),
            state: "stopped".into(),
            detail: String::new()
        }
    );
    let _ = events.recv().await;
    let waiting = next(&mut events);
    let long = format!(
        r#"{{"app":"focus-guard","level":"error","text":"{}"}}"#,
        "x".repeat(20_000)
    );
    assert_eq!(rig.post("/od/api/log", &long).await.status, 200);
    match waiting.await {
        AppEvent::Log { text, level, .. } => {
            assert_eq!(level, "error");
            assert_eq!(text.chars().count(), 4000);
        }
        other => panic!("{other:?}"),
    }
    let _ = events.recv().await;

    // What is not in the contract is refused and reaches nobody.
    for (path, body, status) in [
        (
            "/od/api/state",
            r#"{"app":"focus-guard","state":"dancing"}"#,
            400,
        ),
        ("/od/api/state", r#"{"app":"focus-guard"}"#, 400),
        (
            "/od/api/state",
            r#"{"app":"no-such-app","state":"running"}"#,
            404,
        ),
        (
            "/od/api/state",
            r#"{"app":"../focus-guard","state":"running"}"#,
            404,
        ),
        ("/od/api/state", r#"{"state":"running"}"#, 404),
        ("/od/api/state", "not json", 400),
        ("/od/api/state", r#"["focus-guard","running"]"#, 400),
        ("/od/api/state", "", 400),
        (
            "/od/api/log",
            r#"{"app":"focus-guard","level":"shout","text":"x"}"#,
            400,
        ),
        (
            "/od/api/log",
            r#"{"app":"no-such-app","level":"info","text":"x"}"#,
            404,
        ),
    ] {
        let reply = rig.post(path, body).await;
        assert_eq!(reply.status, status, "{path} {body}");
        assert_eq!(reply.json()["ok"], false, "{path} {body}");
    }
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_path_climbs_out_of_an_apps_folder() {
    let rig = Rig::start("server-climb", None).await;
    let port = rig.port();
    save(&rig.apps, "other-app");
    rig.apps
        .add_file("focus-guard", "clip.mp3", b"sound")
        .unwrap();
    // Things a climb would be after.
    std::fs::write(rig.dir.join("secret.txt"), "secret").unwrap();
    std::fs::write(rig.apps.dir().join("loose.mp3"), "loose").unwrap();

    let attempts = [
        "/a/focus-guard/files/../app.json",
        "/a/focus-guard/files/../../other-app/app.js",
        "/a/focus-guard/files/../../../secret.txt",
        "/a/focus-guard/files/..%2fapp.json",
        "/a/focus-guard/files/..%2Fapp.json",
        "/a/focus-guard/files/%2e%2e/app.json",
        "/a/focus-guard/files/%2e%2e%2f%2e%2e%2f%2e%2e%2fsecret.txt",
        "/a/focus-guard/files/..%5c..%5csecret.txt",
        "/a/focus-guard/files/..\\..\\secret.txt",
        "/a/focus-guard/files/clip.mp3%00.html",
        "/a/focus-guard/files//etc/passwd",
        "/a/focus-guard/files/C:/Windows/win.ini",
        "/a/focus-guard/files/./clip.mp3",
        "/a/focus-guard/files/.tmp-1-1",
        "/a/focus-guard/../loose.mp3",
        "/a/focus-guard/..",
        "/a/../secret.txt",
        "/a/..%2fsecret.txt",
        "/a/%2e%2e/secret.txt",
        "/a/focus-guard%2ffiles%2fclip.mp3",
        "/a/.%2e/secret.txt",
        "/../secret.txt",
        "/..",
        "//etc/passwd",
        "/a//focus-guard/",
        "/a/Focus-Guard/",
        "/a/focus-guard/files/clip.mp3/",
        "/a/focus-guard/files/clip.mp3/..",
        "/od/../a/focus-guard/app.js",
        "/od/vendor/models/../../../secret.txt",
        "/od/vendor/tasks-vision/../../../secret.txt",
        "/od/vendor/tasks-vision/%2e%2e/%2e%2e/secret.txt",
        "/od/vendor/../sdk.js",
    ];
    for path in attempts {
        let reply = get(port, path).await;
        assert_eq!(reply.status, 404, "{path}");
        let text = reply.text();
        assert!(
            !text.contains("secret") && !text.contains("loose") && !text.contains("export default"),
            "{path}"
        );
        check_safety(&reply, path);
    }
    // The plain address still works, so the refusals above are about the path.
    assert_eq!(
        get(port, "/a/focus-guard/files/clip.mp3").await.body,
        b"sound"
    );
    rig.end().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_leads_outside_is_not_served() {
    use std::os::unix::fs::symlink;
    let rig = Rig::start("server-links", None).await;
    let port = rig.port();
    save(&rig.apps, "other-app");
    rig.apps
        .add_file("focus-guard", "clip.mp3", b"sound")
        .unwrap();
    rig.apps
        .add_file("other-app", "theirs.mp3", b"theirs")
        .unwrap();
    std::fs::write(rig.dir.join("secret.mp3"), "secret").unwrap();
    let files = rig.apps.dir().join("focus-guard/files");

    symlink(rig.dir.join("secret.mp3"), files.join("out.mp3")).unwrap();
    symlink(&rig.dir, files.join("up")).unwrap();
    symlink(
        rig.apps.dir().join("other-app/files/theirs.mp3"),
        files.join("theirs.mp3"),
    )
    .unwrap();
    symlink(files.join("clip.mp3"), files.join("same.mp3")).unwrap();
    for path in [
        "/a/focus-guard/files/out.mp3",
        "/a/focus-guard/files/up/secret.mp3",
        "/a/focus-guard/files/theirs.mp3",
    ] {
        let reply = get(port, path).await;
        assert_eq!(reply.status, 404, "{path}");
        assert!(!reply.text().contains("secret") && !reply.text().contains("theirs"));
    }
    // A link that stays inside the app's own folder is fine.
    assert_eq!(
        get(port, "/a/focus-guard/files/same.mp3").await.body,
        b"sound"
    );

    // A whole app that is a link to a folder elsewhere is not an app.
    std::fs::create_dir_all(rig.dir.join("elsewhere")).unwrap();
    for file in ["app.json", "app.js"] {
        std::fs::copy(
            rig.apps.dir().join("other-app").join(file),
            rig.dir.join("elsewhere").join(file),
        )
        .unwrap();
    }
    symlink(rig.dir.join("elsewhere"), rig.apps.dir().join("linked-app")).unwrap();
    assert_eq!(get(port, "/a/linked-app/").await.status, 404);
    assert_eq!(get(port, "/a/linked-app/app.js").await.status, 404);
    rig.end().await;
}

/// A runner that records what it is asked, can be held in the middle of a run, and can fail.
#[derive(Default)]
struct FakeRunner {
    calls: Mutex<Vec<(String, String)>>,
    hold: AtomicBool,
    fail: AtomicBool,
    entered: Notify,
    release: Notify,
}

#[async_trait]
impl Runner for FakeRunner {
    async fn run(&self, app: &str, task: &str) -> Result<String, String> {
        self.calls
            .lock()
            .unwrap()
            .push((app.to_string(), task.to_string()));
        if self.hold.load(Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err("The window could not be found.".to_string());
        }
        Ok(format!("Did: {task}"))
    }
}

fn run_body(app: &str, task: &str) -> String {
    serde_json::json!({ "app": app, "task": task }).to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_runs_only_for_an_app_the_user_allowed() {
    let runner = Arc::new(FakeRunner::default());
    let rig = Rig::start("server-run", Some(runner.clone())).await;
    let calls = || runner.calls.lock().unwrap().clone();

    // Not allowed: refused, and the runner never hears of it.
    let refused = rig
        .post("/od/api/run", &run_body("focus-guard", "open Notes"))
        .await;
    assert_eq!(refused.status, 403);
    assert_eq!(refused.json()["ok"], false);
    assert!(refused.json()["why"]
        .as_str()
        .unwrap()
        .contains("not allowed"));
    assert!(calls().is_empty());

    // Saying it needs the computer is not the same as the user allowing it.
    let mut needy = Made {
        name: "needy-app".to_string(),
        about: "Wants the computer".to_string(),
        needs: vec!["computer".to_string()],
        code: CODE.replace("focus-guard", "needy-app"),
    };
    rig.apps.save(&needy, "x").unwrap();
    assert_eq!(
        rig.post("/od/api/run", &run_body("needy-app", "open Notes"))
            .await
            .status,
        403
    );
    assert!(calls().is_empty());

    // Allowed: it runs, with the app's name and the task as sent.
    rig.apps.allow("focus-guard", "computer", true).unwrap();
    let ran = rig
        .post(
            "/od/api/run",
            &run_body("focus-guard", "  open Notes\nand start a list "),
        )
        .await;
    assert_eq!(ran.status, 200, "{}", ran.text());
    assert_eq!(
        ran.json(),
        serde_json::json!({ "ok": true, "summary": "Did: open Notes and start a list" })
    );
    assert_eq!(
        calls(),
        [(
            "focus-guard".to_string(),
            "open Notes and start a list".to_string()
        )]
    );

    // The same app again at once: at least five seconds must pass.
    let soon = rig
        .post("/od/api/run", &run_body("focus-guard", "open Notes"))
        .await;
    assert_eq!(soon.status, 403);
    assert!(soon.json()["why"].as_str().unwrap().contains("Wait"));
    assert_eq!(calls().len(), 1);

    // A new version of the app keeps the permission; taking it back works at once.
    rig.apps.allow("needy-app", "computer", true).unwrap();
    needy.code.push_str("// v2\n");
    rig.apps.save(&needy, "x").unwrap();
    assert_eq!(
        rig.post("/od/api/run", &run_body("needy-app", "open Mail"))
            .await
            .status,
        200
    );
    rig.apps.allow("needy-app", "computer", false).unwrap();
    assert_eq!(
        rig.post("/od/api/run", &run_body("needy-app", "open Mail"))
            .await
            .status,
        403
    );
    assert_eq!(calls().len(), 2);

    // The length of a task: 500 characters pass, 501 do not, nothing does not.
    for name in ["long-ok", "long-bad"] {
        save(&rig.apps, name);
        rig.apps.allow(name, "computer", true).unwrap();
    }
    let exact = "\u{e9}".repeat(500);
    assert_eq!(
        rig.post("/od/api/run", &run_body("long-ok", &exact))
            .await
            .status,
        200
    );
    assert_eq!(calls().last().unwrap().1, exact);
    let over = rig
        .post("/od/api/run", &run_body("long-bad", &"a".repeat(501)))
        .await;
    assert_eq!(over.status, 403);
    assert!(over.json()["why"].as_str().unwrap().contains("500"));
    assert_eq!(
        rig.post("/od/api/run", &run_body("long-bad", "   "))
            .await
            .status,
        403
    );
    assert_eq!(
        rig.post("/od/api/run", r#"{"app":"long-bad"}"#)
            .await
            .status,
        403
    );
    assert_eq!(
        rig.post("/od/api/run", r#"{"app":"long-bad","task":5}"#)
            .await
            .status,
        403
    );
    assert_eq!(calls().len(), 3);

    // Unknown apps and broken bodies.
    assert_eq!(
        rig.post("/od/api/run", &run_body("no-such-app", "x"))
            .await
            .status,
        404
    );
    assert_eq!(rig.post("/od/api/run", "{").await.status, 400);
    // And the key, as for every API address.
    let no_key = call(
        rig.port(),
        "POST",
        "/od/api/run",
        &[],
        Some(run_body("long-bad", "x").as_bytes()),
    )
    .await;
    assert_eq!(no_key.status, 401);

    // A run that fails says why.
    runner.fail.store(true, Ordering::SeqCst);
    let failed = rig
        .post("/od/api/run", &run_body("long-bad", "open Notes"))
        .await;
    assert_eq!(failed.status, 500);
    assert_eq!(
        failed.json(),
        serde_json::json!({ "ok": false, "why": "The window could not be found." })
    );
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_task_at_a_time() {
    let runner = Arc::new(FakeRunner::default());
    let rig = Arc::new(Rig::start("server-busy", Some(runner.clone())).await);
    for name in ["first-app", "second-app"] {
        save(&rig.apps, name);
        rig.apps.allow(name, "computer", true).unwrap();
    }

    runner.hold.store(true, Ordering::SeqCst);
    let held = {
        let rig = rig.clone();
        tokio::spawn(async move {
            rig.post("/od/api/run", &run_body("first-app", "a long job"))
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), runner.entered.notified())
        .await
        .expect("the first run started");

    // While it runs, no other app's task starts.
    let busy = rig
        .post("/od/api/run", &run_body("second-app", "another job"))
        .await;
    assert_eq!(busy.status, 403);
    assert!(busy.json()["why"]
        .as_str()
        .unwrap()
        .contains("Another task"));
    assert_eq!(runner.calls.lock().unwrap().len(), 1);
    // The rest of the server keeps answering meanwhile.
    assert_eq!(get(rig.port(), "/od/sdk.js").await.status, 200);

    runner.hold.store(false, Ordering::SeqCst);
    runner.release.notify_one();
    let first = held.await.unwrap();
    assert_eq!(first.status, 200);
    assert_eq!(first.json()["summary"], "Did: a long job");

    // Now the other app may run: the pause is per app, and it has not run yet.
    let second = rig
        .post("/od/api/run", &run_body("second-app", "another job"))
        .await;
    assert_eq!(second.status, 200, "{}", second.text());
    // But the first must wait.
    assert_eq!(
        rig.post("/od/api/run", &run_body("first-app", "again"))
            .await
            .status,
        403
    );
    assert_eq!(runner.calls.lock().unwrap().len(), 2);
    Arc::into_inner(rig).unwrap().end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_runner_every_task_is_refused() {
    let rig = Rig::start("server-norunner", None).await;
    rig.apps.allow("focus-guard", "computer", true).unwrap();
    let reply = rig
        .post("/od/api/run", &run_body("focus-guard", "open Notes"))
        .await;
    assert_eq!(reply.status, 403);
    assert_eq!(reply.json()["ok"], false);
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_outside_the_limits_get_a_short_answer_and_the_server_lives_on() {
    let rig = Rig::start("server-limits", None).await;
    let port = rig.port();
    let host = format!("Host: 127.0.0.1:{port}\r\n");

    // A body over 64 KiB, announced or not.
    let big = "x".repeat(70_000);
    let reply = rig.post("/od/api/log", &big).await;
    assert_eq!(reply.status, 413);
    check_safety(&reply, "413");
    let exact = format!(
        r#"{{"app":"focus-guard","level":"info","text":"{}"}}"#,
        "y".repeat(65_000)
    );
    assert!(exact.len() <= opendive_apps::BODY_MAX);
    assert_eq!(rig.post("/od/api/log", &exact).await.status, 200);
    let no_length = format!(
        "POST /od/api/log HTTP/1.1\r\n{host}X-OpenDive-Key: {}\r\n\r\n{{}}",
        rig.server.key()
    );
    assert_eq!(send(port, no_length.as_bytes()).await.status, 411);
    let chunked = format!("POST /od/api/log HTTP/1.1\r\n{host}Transfer-Encoding: chunked\r\n\r\n2\r\n{{}}\r\n0\r\n\r\n");
    assert_eq!(send(port, chunked.as_bytes()).await.status, 501);
    let both = format!(
        "POST /od/api/log HTTP/1.1\r\n{host}Content-Length: 2\r\nContent-Length: 20\r\n\r\n{{}}"
    );
    assert_eq!(send(port, both.as_bytes()).await.status, 400);

    // Headers and addresses that are too long.
    let long_path = format!("GET /{} HTTP/1.1\r\n{host}\r\n", "a".repeat(3000));
    assert_eq!(send(port, long_path.as_bytes()).await.status, 414);
    let big_head = format!(
        "GET /od/sdk.js HTTP/1.1\r\n{host}X-Fill: {}\r\n\r\n",
        "f".repeat(20_000)
    );
    assert_eq!(send(port, big_head.as_bytes()).await.status, 431);
    let many: String = (0..80).map(|i| format!("X-{i}: 1\r\n")).collect();
    assert_eq!(
        send(
            port,
            format!("GET /od/sdk.js HTTP/1.1\r\n{host}{many}\r\n").as_bytes()
        )
        .await
        .status,
        431
    );

    // Methods and versions that are not spoken, and plain noise.
    for method in ["PUT", "DELETE", "PATCH", "OPTIONS", "CONNECT", "TRACE"] {
        let reply = call(port, method, "/a/focus-guard/app.js", &[], None).await;
        assert_eq!(reply.status, 405, "{method}");
    }
    assert_eq!(
        send(
            port,
            format!("GET /od/sdk.js HTTP/2.0\r\n{host}\r\n").as_bytes()
        )
        .await
        .status,
        505
    );
    for noise in [
        b"\r\n\r\n".as_slice(),
        b"hello\r\n\r\n",
        b"GET\r\n\r\n",
        b"GET /od/sdk.js\r\n\r\n",
        b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03\r\n\r\n",
        b"GET /od/sdk.js HTTP/1.1\r\nHost: a\r\n folded: x\r\n\r\n",
        b"GET /od/sdk.js HTTP/1.1\r\nNo colon here\r\n\r\n",
    ] {
        let reply = send(port, noise).await;
        assert_eq!(reply.status, 400, "{:?}", String::from_utf8_lossy(noise));
        assert!(reply.body.len() < 200, "a short plain answer");
    }
    // A client that connects and says nothing, or leaves in the middle, costs nothing.
    drop(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap(),
    );
    assert_eq!(
        send(port, b"GET /od/sdk.js HTTP/1.1\r\nHo").await.status,
        408
    );

    // Many at once.
    let mut all = Vec::new();
    for _ in 0..40 {
        all.push(tokio::spawn(
            async move { get(port, "/od/sdk.js").await.status },
        ));
    }
    for one in all {
        assert_eq!(one.await.unwrap(), 200);
    }
    // After all of that it still answers.
    assert_eq!(get(port, "/a/focus-guard/app.js").await.text(), CODE);
    rig.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_listens_on_this_computer_only() {
    let rig = Rig::start("server-local", None).await;
    let port = rig.port();
    assert_eq!(get(port, "/od/sdk.js").await.status, 200);
    // The same port on the other loopback address is not this server.
    if let Ok(Ok(mut other)) = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect(("::1", port)),
    )
    .await
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let request = format!("GET /od/sdk.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        let _ = other.write_all(request.as_bytes()).await;
        let mut raw = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), other.read_to_end(&mut raw)).await;
        assert!(!String::from_utf8_lossy(&raw).contains(include_str!("../web/sdk.js").trim()));
    }
    // The page's address carries the key of its own app, never the server's key.
    assert_eq!(
        rig.server.url_of("focus-guard"),
        format!(
            "http://127.0.0.1:{port}/a/focus-guard/?k={}",
            rig.server.key_of("focus-guard")
        )
    );
    assert_ne!(rig.server.key_of("focus-guard"), rig.server.key());
    assert!(!rig.server.url_of("focus-guard").contains(rig.server.key()));
    rig.end().await;
}

async fn find(dir: PathBuf) -> Option<opendive_apps::Running> {
    tokio::task::spawn_blocking(move || running(&dir))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_server_can_be_found_and_is_forgotten_when_it_stops() {
    let dir = scratch("server-info");
    let apps = Apps::at(dir.join("apps"));
    save(&apps, "focus-guard");
    assert_eq!(find(dir.join("apps")).await, None, "nothing runs yet");

    let opts = |port: u16| ServeOpts {
        port,
        cache_dir: dir.join("cache"),
        runner: None,
        offline: true,
    };
    let server = Server::start(apps.clone(), opts(free_port()))
        .await
        .unwrap();
    let info = dir.join("apps/.server.json");
    assert!(info.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&info).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "only the user can read the key");
    }
    let found = find(dir.join("apps")).await.expect("the server is found");
    assert_eq!(found.port, server.port());
    assert_eq!(found.key, server.key());
    assert_eq!(found.pid, std::process::id());
    assert_eq!(url_for(&found, "focus-guard"), server.url_of("focus-guard"));
    // The file is not an app and is not served.
    assert!(apps.list().iter().all(|m| m.name == "focus-guard"));
    assert_eq!(get(server.port(), "/a/.server.json").await.status, 404);

    // A second server for the same folder is refused; the first keeps its file.
    let second = Server::start(apps.clone(), opts(free_port())).await;
    assert!(second.err().unwrap().contains("already running"));
    assert_eq!(find(dir.join("apps")).await.unwrap().port, server.port());
    // A port that is taken is an error in plain words.
    let taken = Server::start(Apps::at(dir.join("other")), opts(server.port())).await;
    assert!(taken.err().unwrap().contains(&server.port().to_string()));

    let port = server.port();
    server.stop().await;
    assert!(!info.exists(), "the file is removed on stop");
    assert_eq!(find(dir.join("apps")).await, None);
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "nothing listens any more"
    );

    // A file left behind by a server that died names nobody, and a new start replaces it.
    for stale in [
        format!(
            r#"{{"port":{},"key":"{}","pid":1}}"#,
            free_port(),
            "ab".repeat(16)
        ),
        r#"{"port":1,"key":"zz\r\nX-Evil: 1","pid":1}"#.to_string(),
        "not json".to_string(),
    ] {
        std::fs::write(&info, stale).unwrap();
        assert_eq!(find(dir.join("apps")).await, None);
    }
    let again = Server::start(apps.clone(), opts(free_port()))
        .await
        .unwrap();
    assert_eq!(find(dir.join("apps")).await.unwrap().key, again.key());
    assert_ne!(again.key(), found.key, "a new key for every start");

    // A file that names a live server but the wrong key is not this folder's server.
    let wrong = format!(
        r#"{{"port":{},"key":"{}","pid":{}}}"#,
        again.port(),
        "cd".repeat(16),
        std::process::id()
    );
    std::fs::write(&info, &wrong).unwrap();
    assert_eq!(find(dir.join("apps")).await, None);
    // Dropping a server stops it too, and leaves a file that is not its own alone.
    let port = again.port();
    drop(again);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err());
    assert_eq!(std::fs::read_to_string(&info).unwrap(), wrong);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn with_no_port_named_one_from_the_contracts_range_is_taken() {
    let dir = scratch("server-port");
    let apps = Apps::at(dir.join("apps"));
    save(&apps, "focus-guard");
    // An empty cache folder means one inside the apps folder.
    let server = Server::start(
        apps.clone(),
        ServeOpts {
            offline: true,
            ..ServeOpts::default()
        },
    )
    .await
    .unwrap();
    assert!(
        (47800..=47820).contains(&server.port()),
        "{}",
        server.port()
    );
    assert_eq!(get(server.port(), "/a/focus-guard/").await.status, 200);
    // Offline and not cached: said plainly, and nothing was fetched.
    let vendor = get(server.port(), "/od/vendor/tasks-vision/vision_bundle.mjs").await;
    assert_eq!(vendor.status, 503);
    assert_eq!(
        get(server.port(), "/od/vendor/left-pad/index.js")
            .await
            .status,
        404
    );
    server.stop().await;
    assert!(
        apps.list().iter().all(|m| m.name == "focus-guard"),
        "the cache folder is not an app"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Not run by default: it fetches the pinned MediaPipe bundle, its wasm and one model from the
/// real hosts, the way a first page load does. Run it by hand with `--ignored`.
#[ignore = "goes to the internet"]
#[tokio::test(flavor = "multi_thread")]
async fn the_real_hosts_serve_what_is_pinned() {
    let dir = scratch("server-real");
    let apps = Apps::at(dir.join("apps"));
    save(&apps, "focus-guard");
    let opts = |offline: bool| ServeOpts {
        port: free_port(),
        cache_dir: dir.join("cache"),
        runner: None,
        offline,
    };
    let table: serde_json::Value =
        serde_json::from_str(include_str!("../web/vendor.json")).unwrap();
    let model = table["models"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let wanted = [
        (
            "/od/vendor/tasks-vision/vision_bundle.mjs".to_string(),
            "text/javascript; charset=utf-8",
        ),
        (
            "/od/vendor/tasks-vision/wasm/vision_wasm_internal.js".to_string(),
            "text/javascript; charset=utf-8",
        ),
        (
            "/od/vendor/tasks-vision/wasm/vision_wasm_internal.wasm".to_string(),
            "application/wasm",
        ),
        (
            format!("/od/vendor/models/{model}"),
            "application/octet-stream",
        ),
    ];
    let fetch = |port: u16, path: String| async move {
        let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        send_within(port, request.as_bytes(), Duration::from_secs(280)).await
    };

    let server = Server::start(apps.clone(), opts(false)).await.unwrap();
    let mut sizes = Vec::new();
    for (path, kind) in &wanted {
        let started = std::time::Instant::now();
        let reply = fetch(server.port(), path.clone()).await;
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
        assert_eq!(reply.header("content-type"), Some(*kind), "{path}");
        assert!(!reply.body.is_empty(), "{path}");
        eprintln!(
            "{path}: {} bytes, first load {} ms",
            reply.body.len(),
            started.elapsed().as_millis()
        );
        sizes.push(reply.body.len());
    }
    assert_eq!(
        &fetch(server.port(), wanted[2].0.clone()).await.body[..4],
        b"\0asm"
    );
    // A file the package does not have is a plain 404, and it is not kept.
    assert_eq!(
        fetch(
            server.port(),
            "/od/vendor/tasks-vision/no-such-file.js".to_string()
        )
        .await
        .status,
        404
    );
    server.stop().await;

    // The same cache without the internet.
    let offline = Server::start(apps, opts(true)).await.unwrap();
    for ((path, _), size) in wanted.iter().zip(&sizes) {
        let started = std::time::Instant::now();
        let reply = fetch(offline.port(), path.clone()).await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.body.len(), *size, "{path}");
        eprintln!(
            "{path}: from the cache in {} ms",
            started.elapsed().as_millis()
        );
    }
    offline.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
