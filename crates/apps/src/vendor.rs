// The vendor cache: the MediaPipe package files and models a mini app page loads, fetched once
// from the internet and then served from this computer.
// Invariants: only what `web/vendor.json` pins is ever fetched: a file of a pinned npm package
// at its pinned version from the package host, or a model at exactly the address in the table;
// https only; a redirect is never followed, so the answer comes from the address that was
// asked or not at all; a file larger than the cap is refused; a download is written under a
// temporary name in a folder no route serves and renamed when it is whole, so a partial file
// is never served; with `offline` nothing is fetched at all. The host and the http exception
// can only be changed from this crate's own tests.
//
// The path inside a package is chosen by the page, so a mini app could spell what the camera
// saw into paths that do not exist and have this cache carry them to the package host. Two
// things bound that: a package entry may list its `files`, and then nothing else is asked for;
// and only a few addresses that bring no file back may go out in a stretch of time. A model
// has one fixed address and is not counted.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use serde::Deserialize;

use crate::names::plain_segment;
use crate::store::make_dir;

/// Where pinned npm packages come from.
pub(crate) const NPM_BASE: &str = "https://cdn.jsdelivr.net/npm";
/// The largest file kept. The biggest pinned file today is MediaPipe's 14.8 MB wasm.
pub(crate) const MAX_VENDOR_BYTES: u64 = 64 * 1024 * 1024;
/// A leftover partial download older than this is deleted when a cache opens.
const STALE_PART: Duration = Duration::from_secs(3600);
/// How many package addresses that bring no file back may reach the package host within
/// `TRY_WINDOW`. A page that is not making paths up needs none.
pub(crate) const TRY_BUDGET: u32 = 16;
/// The stretch of time `TRY_BUDGET` is counted over.
pub(crate) const TRY_WINDOW: Duration = Duration::from_secs(600);

/// One pinned npm package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Package {
    pub npm: String,
    pub version: String,
    /// The only paths that may be fetched, when the table lists them. None: any plain path.
    pub files: Option<Vec<String>>,
}

/// What `web/vendor.json` pins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pins {
    packages: BTreeMap<String, Package>,
    models: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawPins {
    #[serde(default)]
    packages: BTreeMap<String, RawPackage>,
    #[serde(default)]
    models: BTreeMap<String, RawModel>,
}

#[derive(Deserialize)]
struct RawPackage {
    npm: String,
    version: String,
    #[serde(default)]
    files: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawModel {
    Url(String),
    Entry { url: String },
}

impl Pins {
    /// The table built into the program.
    pub(crate) fn built_in() -> Arc<Pins> {
        static PINS: OnceLock<Arc<Pins>> = OnceLock::new();
        PINS.get_or_init(|| {
            // A table that does not parse pins nothing. A test keeps that from shipping.
            Arc::new(Pins::parse(crate::http::VENDOR_JSON, false).unwrap_or_default())
        })
        .clone()
    }

    /// Read a table. Every entry must be pinned exactly: a real version, never a tag such as
    /// "latest", and an https address. `allow_http` is for tests against a local server.
    pub(crate) fn parse(text: &str, allow_http: bool) -> Result<Pins, String> {
        let raw: RawPins =
            serde_json::from_str(text).map_err(|e| format!("vendor.json does not parse: {e}"))?;
        let mut pins = Pins::default();
        for (key, package) in raw.packages {
            if !plain_segment(&key) || key == "models" {
                return Err(format!(
                    "vendor.json: \"{key}\" is not a usable package key"
                ));
            }
            if !valid_npm_name(&package.npm) || !valid_version(&package.version) {
                return Err(format!(
                    "vendor.json: \"{key}\" is not pinned to an exact version of an npm package"
                ));
            }
            let listed = package.files.iter().flatten();
            if let Some(bad) = listed.clone().find(|f| !f.split('/').all(plain_segment)) {
                return Err(format!(
                    "vendor.json: \"{bad}\" in the files of \"{key}\" is not a plain path"
                ));
            }
            pins.packages.insert(
                key,
                Package {
                    npm: package.npm,
                    version: package.version,
                    files: package.files,
                },
            );
        }
        for (file, model) in raw.models {
            let url = match model {
                RawModel::Url(url) | RawModel::Entry { url } => url,
            };
            if !plain_segment(&file) || !valid_url(&url, allow_http) {
                return Err(format!(
                    "vendor.json: the model \"{file}\" needs a plain file name and an https address"
                ));
            }
            pins.models.insert(file, url);
        }
        Ok(pins)
    }

    pub(crate) fn package(&self, key: &str) -> Option<&Package> {
        self.packages.get(key)
    }

    pub(crate) fn model(&self, file: &str) -> Option<&str> {
        self.models.get(file).map(String::as_str)
    }
}

/// An npm package name: "name" or "@scope/name", lower case.
fn valid_npm_name(name: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 100
            && p.as_bytes()[0].is_ascii_alphanumeric()
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    };
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, name)| part(scope) && part(name)),
        None => part(name),
    }
}

/// An exact version such as "1.4.0" or "0.10.22-rc.1". A tag ("latest") or a range is not one.
fn valid_version(version: &str) -> bool {
    let b = version.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && b[0].is_ascii_digit()
        && version.contains('.')
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || b".+-".contains(c))
}

fn valid_url(url: &str, allow_http: bool) -> bool {
    let rest = match url.strip_prefix("https://") {
        Some(rest) => rest,
        None if allow_http => match url.strip_prefix("http://") {
            Some(rest) => rest,
            None => return false,
        },
        None => return false,
    };
    !rest.is_empty()
        && url.len() <= 500
        && rest.as_bytes()[0].is_ascii_alphanumeric()
        && url
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~:/?=&%+@".contains(&b))
}

/// Where the cache fetches from and how much it takes. Production uses `Source::default()`;
/// only this crate's tests build another.
pub(crate) struct Source {
    pub pins: Arc<Pins>,
    pub npm_base: String,
    pub allow_http: bool,
    pub max_bytes: u64,
}

impl Default for Source {
    fn default() -> Self {
        Source {
            pins: Pins::built_in(),
            npm_base: NPM_BASE.to_string(),
            allow_http: false,
            max_bytes: MAX_VENDOR_BYTES,
        }
    }
}

/// What a page asks the cache for.
pub(crate) enum Wanted<'a> {
    /// A file of a pinned package: the key in vendor.json and the path inside the package.
    Package { key: &'a str, path: &'a [&'a str] },
    /// A model by its file name in vendor.json.
    Model(&'a str),
}

/// Why the cache has no file to give.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// Not in vendor.json, or not a plain path.
    NotPinned,
    /// The host does not have it.
    NotFound,
    /// Not cached, and the cache may not fetch.
    Offline,
    /// Too many addresses that brought no file back were asked for lately.
    Spent,
    /// Larger than the cap.
    TooLarge,
    /// The host could not be reached or answered badly.
    Upstream(String),
    /// This computer's disk refused.
    Disk(String),
}

/// A cached file, ready to serve.
#[derive(Debug)]
pub(crate) struct Hit {
    pub path: PathBuf,
    /// What pins the content: the package version or a print of the model's address. Part of
    /// the ETag, so a browser never reuses a file from another version.
    pub pin: String,
}

pub(crate) struct Cache {
    dir: PathBuf,
    source: Source,
    offline: bool,
    client: OnceLock<Option<reqwest::Client>>,
    /// One download at a time for each file.
    gates: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    next_part: AtomicU64,
    /// When the current stretch of `TRY_WINDOW` began, and how many package addresses went
    /// out in it that have not (or not yet) brought a file back.
    tries: Mutex<(Instant, u32)>,
}

impl Cache {
    pub(crate) fn new(dir: PathBuf, source: Source, offline: bool) -> Cache {
        let cache = Cache {
            dir,
            source,
            offline,
            client: OnceLock::new(),
            gates: Mutex::new(HashMap::new()),
            next_part: AtomicU64::new(0),
            tries: Mutex::new((Instant::now(), 0)),
        };
        cache.sweep();
        cache
    }

    /// The file from the cache, fetched first when it is pinned, missing and fetching is on.
    pub(crate) async fn file(&self, wanted: Wanted<'_>) -> Result<Hit, Miss> {
        let (local, url, pin) = self.locate(&wanted)?;
        if let Some(path) = self.cached(&local) {
            return Ok(Hit { path, pin });
        }
        if self.offline {
            return Err(Miss::Offline);
        }
        // A package path is the page's choice, a model's address is not.
        let counted = matches!(wanted, Wanted::Package { .. });
        let gate = self.gate(&local);
        let fetched = {
            let _held = gate.lock().await;
            // Another request may have fetched it while this one waited.
            match self.cached(&local) {
                Some(_) => Ok(()),
                None => self.fetch_within_budget(&url, &local, counted).await,
            }
        };
        self.gates.lock().remove(&local);
        fetched?;
        match self.cached(&local) {
            Some(path) => Ok(Hit { path, pin }),
            None => Err(Miss::Disk("the downloaded file is not there".to_string())),
        }
    }

    /// Where a wanted file lives in the cache, where it comes from, and what pins it.
    fn locate(&self, wanted: &Wanted<'_>) -> Result<(PathBuf, String, String), Miss> {
        match wanted {
            Wanted::Package { key, path } => {
                let package = self.source.pins.package(key).ok_or(Miss::NotPinned)?;
                if path.is_empty() || path.len() > 8 || !path.iter().all(|s| plain_segment(s)) {
                    return Err(Miss::NotPinned);
                }
                let joined = path.join("/");
                if package
                    .files
                    .as_ref()
                    .is_some_and(|files| !files.contains(&joined))
                {
                    return Err(Miss::NotPinned);
                }
                let mut local = self
                    .dir
                    .join("packages")
                    .join(format!("{key}@{}", package.version));
                local.extend(path.iter());
                let url = format!(
                    "{}/{}@{}/{joined}",
                    self.source.npm_base, package.npm, package.version
                );
                Ok((local, url, package.version.clone()))
            }
            Wanted::Model(file) => {
                let url = self.source.pins.model(file).ok_or(Miss::NotPinned)?;
                // The address is part of the place, so a model that moves is fetched again.
                let pin = format!("{:016x}", fnv1a(url.as_bytes()));
                let local = self.dir.join("models").join(&pin).join(file);
                Ok((local, url.to_string(), pin))
            }
        }
    }

    /// The real path of a cached file, when it is there and inside the cache folder.
    fn cached(&self, local: &Path) -> Option<PathBuf> {
        let root = std::fs::canonicalize(&self.dir).ok()?;
        let real = std::fs::canonicalize(local).ok()?;
        (real.starts_with(&root) && real.is_file()).then_some(real)
    }

    fn gate(&self, local: &Path) -> Arc<tokio::sync::Mutex<()>> {
        self.gates
            .lock()
            .entry(local.to_path_buf())
            .or_default()
            .clone()
    }

    fn client(&self) -> Result<&reqwest::Client, Miss> {
        self.client
            .get_or_init(|| {
                let mut builder = reqwest::Client::builder()
                    .user_agent(concat!("opendive/", env!("CARGO_PKG_VERSION")))
                    .connect_timeout(Duration::from_secs(10))
                    .read_timeout(Duration::from_secs(30))
                    .timeout(Duration::from_secs(600))
                    // A redirect could lead to another host or another package. What is
                    // pinned is an address, so only that address may answer.
                    .redirect(reqwest::redirect::Policy::none())
                    .https_only(!self.source.allow_http);
                if self.source.allow_http {
                    // A test's local server must not go through a proxy.
                    builder = builder.no_proxy();
                }
                builder.build().ok()
            })
            .as_ref()
            .ok_or_else(|| Miss::Upstream("no connection could be set up".to_string()))
    }

    /// `fetch`, but a counted address goes out only while the budget lasts. The try is taken
    /// before anything is sent and given back when a file came of it, so requests that arrive
    /// together cannot go past the budget together.
    async fn fetch_within_budget(
        &self,
        url: &str,
        local: &Path,
        counted: bool,
    ) -> Result<(), Miss> {
        if !counted {
            return self.fetch(url, local).await.map_err(|(miss, _)| miss);
        }
        if !self.take_try() {
            return Err(Miss::Spent);
        }
        match self.fetch(url, local).await {
            Ok(()) => {
                self.give_back_try();
                Ok(())
            }
            Err((miss, sent)) => {
                // Nothing left this computer, so nothing was carried out.
                if !sent {
                    self.give_back_try();
                }
                Err(miss)
            }
        }
    }

    fn take_try(&self) -> bool {
        let mut tries = self.tries.lock();
        if tries.0.elapsed() >= TRY_WINDOW {
            *tries = (Instant::now(), 0);
        }
        if tries.1 >= TRY_BUDGET {
            return false;
        }
        tries.1 += 1;
        true
    }

    fn give_back_try(&self) {
        let mut tries = self.tries.lock();
        tries.1 = tries.1.saturating_sub(1);
    }

    /// Download `url` into the cache as `local`. The error says with `true` that the request
    /// may have reached the host.
    async fn fetch(&self, url: &str, local: &Path) -> Result<(), (Miss, bool)> {
        if !valid_url(url, self.source.allow_http) {
            return Err((Miss::Upstream("not an https address".to_string()), false));
        }
        let client = self.client().map_err(|miss| (miss, false))?;
        let mut res = client
            .get(url)
            .send()
            .await
            .map_err(|e| (Miss::Upstream(plain(&e).to_string()), !e.is_connect()))?;
        self.keep(&mut res, local)
            .await
            .map_err(|miss| (miss, true))
    }

    /// Check the answer and move its body into the cache as `local`.
    async fn keep(&self, res: &mut reqwest::Response, local: &Path) -> Result<(), Miss> {
        let status = res.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(Miss::NotFound);
        }
        if status != reqwest::StatusCode::OK {
            return Err(Miss::Upstream(format!(
                "the host answered {}",
                status.as_u16()
            )));
        }
        let expected = res.content_length();
        if expected.is_some_and(|n| n > self.source.max_bytes) {
            return Err(Miss::TooLarge);
        }

        let parts = self.dir.join("tmp");
        make_dir(&parts).map_err(Miss::Disk)?;
        let part = parts.join(format!(
            "{}-{}.part",
            std::process::id(),
            self.next_part.fetch_add(1, Ordering::Relaxed)
        ));
        let moved = match self.receive(res, &part, expected).await {
            Ok(()) => local
                .parent()
                .map_or(Ok(()), make_dir)
                .and_then(|_| {
                    std::fs::rename(&part, local)
                        .map_err(|e| format!("Could not keep {}: {e}", local.display()))
                })
                .map_err(Miss::Disk),
            Err(miss) => Err(miss),
        };
        if moved.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        moved
    }

    /// Write the body to `part`, counting as it comes so the cap holds even when the host does
    /// not say how much it will send.
    async fn receive(
        &self,
        res: &mut reqwest::Response,
        part: &Path,
        expected: Option<u64>,
    ) -> Result<(), Miss> {
        use std::io::Write;
        let disk =
            |e: std::io::Error| Miss::Disk(format!("Could not write {}: {e}", part.display()));
        let mut file = std::fs::File::create(part).map_err(disk)?;
        let mut total: u64 = 0;
        loop {
            let chunk = res
                .chunk()
                .await
                .map_err(|e| Miss::Upstream(plain(&e).to_string()))?;
            let Some(chunk) = chunk else { break };
            total += chunk.len() as u64;
            if total > self.source.max_bytes {
                return Err(Miss::TooLarge);
            }
            file.write_all(&chunk).map_err(disk)?;
        }
        if expected.is_some_and(|n| n != total) {
            return Err(Miss::Upstream("the download ended early".to_string()));
        }
        file.sync_all().map_err(disk)
    }

    /// Delete partial downloads a crashed run left behind. Recent ones may belong to another
    /// running server that shares this cache, so they stay.
    fn sweep(&self) {
        let Ok(entries) = std::fs::read_dir(self.dir.join("tmp")) else {
            return;
        };
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_some_and(|age| age > STALE_PART);
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// A short reason without the address or anything else from the error.
fn plain(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "the download took too long"
    } else if e.is_connect() {
        "the host could not be reached"
    } else {
        "the download failed"
    }
}

/// FNV-1a, 64 bits. Names a cache folder after a model's address; not a security measure.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{scratch, Upstream};

    fn pins(upstream: &Upstream) -> Arc<Pins> {
        let text = format!(
            r#"{{ "packages": {{ "tasks-vision": {{ "npm": "@mediapipe/tasks-vision", "version": "1.4.0" }} }},
                 "models": {{ "face.task": "{}/models/face/1/face.task", "big.task": "{}/models/big.task" }} }}"#,
            upstream.base(),
            upstream.base()
        );
        Arc::new(Pins::parse(&text, true).unwrap())
    }

    fn cache(dir: &Path, upstream: &Upstream, offline: bool, max_bytes: u64) -> Cache {
        let source = Source {
            pins: pins(upstream),
            npm_base: format!("{}/npm", upstream.base()),
            allow_http: true,
            max_bytes,
        };
        Cache::new(dir.to_path_buf(), source, offline)
    }

    fn bundle() -> Wanted<'static> {
        Wanted::Package {
            key: "tasks-vision",
            path: &["wasm", "vision.js"],
        }
    }

    #[test]
    fn the_built_in_table_parses_and_pins_exact_versions() {
        let pins = Pins::parse(crate::http::VENDOR_JSON, false).expect("web/vendor.json");
        let vision = pins
            .package("tasks-vision")
            .expect("tasks-vision is pinned");
        assert_eq!(vision.npm, "@mediapipe/tasks-vision");
        assert!(valid_version(&vision.version));
        assert!(!pins.models.is_empty(), "at least one model is pinned");
        assert!(pins.models.values().all(|url| url.starts_with("https://")));
        assert_eq!(*Pins::built_in(), pins);
    }

    #[test]
    fn a_table_must_pin_exactly_and_over_https() {
        let bad = [
            r#"{"packages":{"a":{"npm":"left-pad","version":"latest"}}}"#,
            r#"{"packages":{"a":{"npm":"left-pad","version":"^1.0.0"}}}"#,
            r#"{"packages":{"a":{"npm":"../x","version":"1.0.0"}}}"#,
            r#"{"packages":{"a":{"npm":"@scope","version":"1.0.0"}}}"#,
            r#"{"packages":{"models":{"npm":"x","version":"1.0.0"}}}"#,
            r#"{"packages":{"../a":{"npm":"x","version":"1.0.0"}}}"#,
            r#"{"models":{"m.task":"http://example.com/m.task"}}"#,
            r#"{"models":{"m.task":"file:///etc/passwd"}}"#,
            r#"{"models":{"../m.task":"https://example.com/m.task"}}"#,
            r#"{"models":{"m.task":"https://example.com/a b"}}"#,
            "not json",
        ];
        for text in bad {
            assert!(Pins::parse(text, false).is_err(), "{text}");
        }
        let good = r#"{"packages":{"a":{"npm":"@s/n","version":"1.2.3-rc.1","extra":1}},
                       "models":{"m.task":{"url":"https://example.com/m.task"}},"note":"x"}"#;
        let pins = Pins::parse(good, false).unwrap();
        assert_eq!(pins.model("m.task"), Some("https://example.com/m.task"));
        assert_eq!(pins.package("a").unwrap().version, "1.2.3-rc.1");
    }

    #[tokio::test]
    async fn a_pinned_file_is_fetched_once_and_then_comes_from_disk() {
        let upstream = Upstream::start().await;
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            200,
            b"let a = 1;",
        );
        let dir = scratch("vendor-once");
        let cache = cache(&dir, &upstream, false, 1024);

        let first = cache.file(bundle()).await.unwrap();
        assert_eq!(std::fs::read(&first.path).unwrap(), b"let a = 1;");
        assert_eq!(first.pin, "1.4.0");
        let again = cache.file(bundle()).await.unwrap();
        assert_eq!(again.path, first.path);
        assert_eq!(upstream.hits(), 1, "the second read did not go out");
        assert_eq!(
            upstream.paths(),
            ["/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js"]
        );
        // Nothing is left under a temporary name.
        assert_eq!(std::fs::read_dir(dir.join("tmp")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_model_comes_from_exactly_the_address_in_the_table() {
        let upstream = Upstream::start().await;
        upstream.put("/models/face/1/face.task", 200, &[7u8; 300]);
        let dir = scratch("vendor-model");
        let cache = cache(&dir, &upstream, false, 1024);
        let hit = cache.file(Wanted::Model("face.task")).await.unwrap();
        assert_eq!(std::fs::read(&hit.path).unwrap(), vec![7u8; 300]);
        assert_eq!(upstream.paths(), ["/models/face/1/face.task"]);
        assert_eq!(
            cache.file(Wanted::Model("other.task")).await.unwrap_err(),
            Miss::NotPinned
        );
        assert_eq!(
            upstream.hits(),
            1,
            "a model that is not in the table is never asked for"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn what_is_not_pinned_or_not_plain_never_goes_out() {
        let upstream = Upstream::start().await;
        let dir = scratch("vendor-pins");
        let cache = cache(&dir, &upstream, false, 1024);
        let refused: [Wanted<'_>; 6] = [
            Wanted::Package {
                key: "left-pad",
                path: &["index.js"],
            },
            Wanted::Package {
                key: "tasks-vision",
                path: &[],
            },
            Wanted::Package {
                key: "tasks-vision",
                path: &["..", "x.js"],
            },
            Wanted::Package {
                key: "tasks-vision",
                path: &["a/b.js"],
            },
            Wanted::Package {
                key: "tasks-vision",
                path: &[".npmrc"],
            },
            Wanted::Model("../face.task"),
        ];
        for wanted in refused {
            assert_eq!(cache.file(wanted).await.unwrap_err(), Miss::NotPinned);
        }
        assert_eq!(upstream.hits(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_file_over_the_cap_is_refused_and_nothing_is_kept() {
        let upstream = Upstream::start().await;
        upstream.put("/models/big.task", 200, &[1u8; 5000]);
        // The same size without a Content-Length, so only counting can catch it.
        upstream.put_unsized(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            &[2u8; 5000],
        );
        let dir = scratch("vendor-cap");
        let cache = cache(&dir, &upstream, false, 1024);
        assert_eq!(
            cache.file(Wanted::Model("big.task")).await.unwrap_err(),
            Miss::TooLarge
        );
        assert_eq!(cache.file(bundle()).await.unwrap_err(), Miss::TooLarge);
        assert_eq!(
            std::fs::read_dir(dir.join("tmp"))
                .map(|d| d.count())
                .unwrap_or(0),
            0
        );
        assert!(
            !dir.join("models").exists(),
            "nothing of the refused model was kept"
        );
        assert!(
            !dir.join("packages").exists(),
            "nothing of the refused file was kept"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_bad_answer_is_an_error_and_is_not_cached() {
        let upstream = Upstream::start().await;
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            500,
            b"oops",
        );
        let dir = scratch("vendor-bad");
        let cache = cache(&dir, &upstream, false, 1024);
        assert!(matches!(
            cache.file(bundle()).await.unwrap_err(),
            Miss::Upstream(_)
        ));
        assert_eq!(
            cache
                .file(Wanted::Package {
                    key: "tasks-vision",
                    path: &["nothing.js"]
                })
                .await
                .unwrap_err(),
            Miss::NotFound
        );
        // A download that stops before the promised length is thrown away.
        upstream.put_short("/models/face/1/face.task", 400, &[9u8; 100]);
        assert!(matches!(
            cache.file(Wanted::Model("face.task")).await.unwrap_err(),
            Miss::Upstream(_)
        ));
        assert_eq!(
            std::fs::read_dir(dir.join("tmp"))
                .map(|d| d.count())
                .unwrap_or(0),
            0
        );
        // Once the host is well again the file comes through.
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            200,
            b"fine",
        );
        assert_eq!(
            std::fs::read(cache.file(bundle()).await.unwrap().path).unwrap(),
            b"fine"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn offline_serves_what_is_cached_and_fetches_nothing() {
        let upstream = Upstream::start().await;
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            200,
            b"cached",
        );
        upstream.put("/models/face/1/face.task", 200, b"model");
        let dir = scratch("vendor-offline");
        cache(&dir, &upstream, false, 1024)
            .file(bundle())
            .await
            .unwrap();
        assert_eq!(upstream.hits(), 1);

        let offline = cache(&dir, &upstream, true, 1024);
        assert_eq!(
            std::fs::read(offline.file(bundle()).await.unwrap().path).unwrap(),
            b"cached"
        );
        assert_eq!(
            offline.file(Wanted::Model("face.task")).await.unwrap_err(),
            Miss::Offline
        );
        assert_eq!(upstream.hits(), 1, "offline never goes out");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn two_requests_for_one_file_make_one_download() {
        let upstream = Upstream::start().await;
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            200,
            &[3u8; 800],
        );
        let dir = scratch("vendor-two");
        let cache = cache(&dir, &upstream, false, 1024);
        let (a, b) = tokio::join!(cache.file(bundle()), cache.file(bundle()));
        assert_eq!(a.unwrap().path, b.unwrap().path);
        assert_eq!(upstream.hits(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn only_https_goes_out_unless_a_test_says_otherwise() {
        let upstream = Upstream::start().await;
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            200,
            b"x",
        );
        let dir = scratch("vendor-https");
        let source = Source {
            pins: pins(&upstream),
            npm_base: format!("{}/npm", upstream.base()),
            allow_http: false,
            max_bytes: 1024,
        };
        let strict = Cache::new(dir.clone(), source, false);
        assert!(matches!(
            strict.file(bundle()).await.unwrap_err(),
            Miss::Upstream(_)
        ));
        assert_eq!(upstream.hits(), 0);
        assert_eq!(Source::default().npm_base, "https://cdn.jsdelivr.net/npm");
        assert!(!Source::default().allow_http);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_redirect_is_an_error_and_is_not_followed() {
        let upstream = Upstream::start().await;
        let elsewhere = Upstream::start().await;
        elsewhere.put("/evil.js", 200, b"evil();");
        upstream.put_redirect(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            &format!("{}/evil.js", elsewhere.base()),
        );
        upstream.put_redirect("/models/face/1/face.task", "/models/big.task");
        upstream.put("/models/big.task", 200, b"another model");
        let dir = scratch("vendor-redirect");
        let cache = cache(&dir, &upstream, false, 1024);
        assert_eq!(
            cache.file(bundle()).await.unwrap_err(),
            Miss::Upstream("the host answered 302".to_string())
        );
        assert_eq!(
            cache.file(Wanted::Model("face.task")).await.unwrap_err(),
            Miss::Upstream("the host answered 302".to_string())
        );
        assert_eq!(elsewhere.hits(), 0, "the other host was never asked");
        assert_eq!(
            upstream.hits(),
            2,
            "the address it pointed to was never asked"
        );
        assert!(!dir.join("packages").exists() && !dir.join("models").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn only_a_few_addresses_that_bring_nothing_back_go_out() {
        let upstream = Upstream::start().await;
        upstream.put("/npm/@mediapipe/tasks-vision@1.4.0/real.js", 200, b"real");
        upstream.put("/models/face/1/face.task", 200, b"model");
        let dir = scratch("vendor-budget");
        let cache = cache(&dir, &upstream, false, 1024);
        let made_up = |i: usize| format!("frame-{i}.js");
        // A file that exists does not use the budget up, however often it is fetched.
        for _ in 0..3 {
            let wanted = Wanted::Package {
                key: "tasks-vision",
                path: &["real.js"],
            };
            cache.file(wanted).await.unwrap();
        }
        let mut answers = Vec::new();
        for i in 0..40 {
            let name = made_up(i);
            let wanted = Wanted::Package {
                key: "tasks-vision",
                path: &[name.as_str()],
            };
            answers.push(cache.file(wanted).await.unwrap_err());
        }
        let budget = TRY_BUDGET as usize;
        assert!(answers[..budget].iter().all(|m| *m == Miss::NotFound));
        assert!(answers[budget..].iter().all(|m| *m == Miss::Spent));
        assert_eq!(
            upstream.hits(),
            1 + budget,
            "the rest never left this computer"
        );
        // What is cached is still served, and a model still comes: its address is fixed.
        let again = Wanted::Package {
            key: "tasks-vision",
            path: &["real.js"],
        };
        assert!(cache.file(again).await.is_ok());
        assert!(cache.file(Wanted::Model("face.task")).await.is_ok());
        // A new stretch of time starts with a full budget. (A computer that has been up for
        // less than the window cannot name a moment that far back; then this part is skipped.)
        if let Some(long_ago) = Instant::now().checked_sub(TRY_WINDOW) {
            cache.tries.lock().0 = long_ago;
            let name = made_up(99);
            let wanted = Wanted::Package {
                key: "tasks-vision",
                path: &[name.as_str()],
            };
            assert_eq!(cache.file(wanted).await.unwrap_err(), Miss::NotFound);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn requests_that_come_together_cannot_pass_the_budget_together() {
        let upstream = Upstream::start().await;
        let dir = scratch("vendor-budget-burst");
        let cache = Arc::new(cache(&dir, &upstream, false, 1024));
        let mut all = Vec::new();
        for i in 0..60 {
            let cache = cache.clone();
            all.push(tokio::spawn(async move {
                let name = format!("burst-{i}.js");
                let wanted = Wanted::Package {
                    key: "tasks-vision",
                    path: &[name.as_str()],
                };
                cache.file(wanted).await.unwrap_err()
            }));
        }
        let mut spent = 0;
        for one in all {
            if one.await.unwrap() == Miss::Spent {
                spent += 1;
            }
        }
        assert_eq!(upstream.hits(), TRY_BUDGET as usize);
        assert_eq!(spent, 60 - TRY_BUDGET as usize);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_host_that_cannot_be_reached_does_not_use_the_budget_up() {
        // A port nothing listens on: the request never leaves, so nothing is carried out.
        let closed = crate::testing::free_port();
        let dir = scratch("vendor-unreachable");
        let table = r#"{ "packages": { "tasks-vision": { "npm": "@mediapipe/tasks-vision", "version": "1.4.0" } } }"#;
        let source = Source {
            pins: Arc::new(Pins::parse(table, true).unwrap()),
            npm_base: format!("http://127.0.0.1:{closed}/npm"),
            allow_http: true,
            max_bytes: 1024,
        };
        let cache = Cache::new(dir.clone(), source, false);
        for i in 0..(TRY_BUDGET as usize + 5) {
            let name = format!("f{i}.js");
            let wanted = Wanted::Package {
                key: "tasks-vision",
                path: &[name.as_str()],
            };
            assert!(matches!(
                cache.file(wanted).await.unwrap_err(),
                Miss::Upstream(_)
            ));
        }
        assert_eq!(cache.tries.lock().1, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_package_that_lists_its_files_serves_nothing_else() {
        let upstream = Upstream::start().await;
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/wasm/vision.js",
            200,
            b"listed",
        );
        upstream.put(
            "/npm/@mediapipe/tasks-vision@1.4.0/other.js",
            200,
            b"not listed",
        );
        let table = r#"{ "packages": { "tasks-vision": { "npm": "@mediapipe/tasks-vision",
            "version": "1.4.0", "files": ["vision_bundle.mjs", "wasm/vision.js"] } } }"#;
        let dir = scratch("vendor-files");
        let source = Source {
            pins: Arc::new(Pins::parse(table, true).unwrap()),
            npm_base: format!("{}/npm", upstream.base()),
            allow_http: true,
            max_bytes: 1024,
        };
        let cache = Cache::new(dir.clone(), source, false);
        assert_eq!(
            std::fs::read(cache.file(bundle()).await.unwrap().path).unwrap(),
            b"listed"
        );
        for path in [
            &["other.js"][..],
            &["wasm", "other.js"],
            &["vision.js"],
            &["wasm"],
        ] {
            let wanted = Wanted::Package {
                key: "tasks-vision",
                path,
            };
            assert_eq!(cache.file(wanted).await.unwrap_err(), Miss::NotPinned);
        }
        assert_eq!(upstream.hits(), 1, "what is not listed is never asked for");
        // A list must be made of plain paths.
        for bad in ["../x.js", "a//b.js", "/abs.js", "a/../b.js", ""] {
            let table = format!(
                r#"{{"packages":{{"a":{{"npm":"x","version":"1.0.0","files":["{bad}"]}}}}}}"#
            );
            assert!(Pins::parse(&table, false).is_err(), "{bad:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_out_of_the_cache_is_not_served() {
        let upstream = Upstream::start().await;
        let dir = scratch("vendor-link");
        let outside = scratch("vendor-link-outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.js"), b"secret").unwrap();
        let wasm = dir.join("packages").join("tasks-vision@1.4.0").join("wasm");
        std::fs::create_dir_all(&wasm).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.js"), wasm.join("vision.js")).unwrap();
        let cache = cache(&dir, &upstream, true, 1024);
        assert_eq!(cache.file(bundle()).await.unwrap_err(), Miss::Offline);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
