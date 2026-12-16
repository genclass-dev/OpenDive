// Self-update: the release manifest (`latest.json`) and when a downloaded update is installed.
// Invariants: the only network calls are the manifest and the package it names, both through
// the updater plugin, which refuses a package whose signature does not match the public key in
// tauri.conf.json; nothing is installed while a session is running; on Windows, where
// installing restarts the app, nothing is installed while one of its windows is open.
// `latest.json` is written by tools/release/manifest.mjs in the Release workflow;
// release/latest.example.json is one it wrote, and the tests below read it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::state::Shared;
use crate::windows;

/// Every target a release must carry, as `{os}-{arch}` keys of the manifest's `platforms`.
/// The Release workflow builds an update package for exactly these.
pub const REQUIRED_TARGETS: [&str; 4] = [
    "darwin-aarch64",
    "darwin-x86_64",
    "windows-x86_64",
    "windows-aarch64",
];

/// Time between two automatic checks.
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// One platform's package in the manifest.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct PlatformEntry {
    /// The contents of the package's `.sig` file.
    pub signature: String,
    pub url: String,
}

/// The static release manifest the updater reads (`latest.json`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub pub_date: Option<String>,
    pub platforms: BTreeMap<String, PlatformEntry>,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, String> {
        serde_json::from_str(text)
            .map_err(|e| format!("latest.json is not a release manifest: {e}"))
    }

    /// The version, with the leading "v" a tag may carry removed.
    pub fn version(&self) -> Result<semver::Version, String> {
        semver::Version::parse(self.version.trim().trim_start_matches('v'))
            .map_err(|e| format!("version \"{}\": {e}", self.version))
    }

    /// Whether this release is newer than `current`.
    pub fn is_newer_than(&self, current: &str) -> bool {
        match (
            self.version(),
            semver::Version::parse(current.trim().trim_start_matches('v')),
        ) {
            (Ok(new), Ok(cur)) => new > cur,
            _ => false,
        }
    }

    /// The package for a target. The updater looks for `{os}-{arch}-{installer}` first
    /// (installer: "app" on macOS, "nsis" on Windows) and then for `{os}-{arch}`.
    pub fn entry(&self, os: &str, arch: &str, installer: &str) -> Option<&PlatformEntry> {
        self.platforms
            .get(&format!("{os}-{arch}-{installer}"))
            .or_else(|| self.platforms.get(&format!("{os}-{arch}")))
    }

    /// Everything that would stop a platform from updating. Empty means the manifest is good.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let version = match self.version() {
            Ok(version) => Some(version),
            Err(e) => {
                out.push(e);
                None
            }
        };
        for target in REQUIRED_TARGETS {
            let Some((os, arch)) = target.split_once('-') else {
                continue;
            };
            let installer = if os == "darwin" { "app" } else { "nsis" };
            match self.entry(os, arch, installer) {
                None => out.push(format!("no package for {target}")),
                Some(entry) => {
                    if !entry.url.starts_with("https://") {
                        out.push(format!("{target}: the url must start with https://"));
                    }
                    let wanted = if os == "darwin" {
                        ".app.tar.gz"
                    } else {
                        ".exe"
                    };
                    let path = entry.url.split(['?', '#']).next().unwrap_or("");
                    if !path.ends_with(wanted) {
                        out.push(format!(
                            "{target}: the url must point at the {wanted} package"
                        ));
                    }
                    if let Some(problem) = signature_problem(&entry.signature, version.as_ref()) {
                        out.push(format!("{target}: {problem}"));
                    }
                }
            }
        }
        out
    }
}

/// What is wrong with a manifest signature, if anything. A good one is the text of the
/// package's `.sig` file: base64 of a minisign signature, which opens with a comment line.
/// The bundler also writes the version it built into the signature, and the updater refuses a
/// package whose signed version is not the manifest's, so a signature that names another
/// version is a problem too.
fn signature_problem(signature: &str, version: Option<&semver::Version>) -> Option<String> {
    use base64::Engine;
    let signature = signature.trim();
    if signature.is_empty() {
        return Some("the signature is empty".into());
    }
    if signature.starts_with("http") || signature.ends_with(".sig") {
        return Some(
            "the signature must be the contents of the .sig file, not a link to it".into(),
        );
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(signature)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let text = match decoded {
        Some(text) if text.starts_with("untrusted comment:") => text,
        _ => return Some("the signature is not the contents of a .sig file".into()),
    };
    let signed = signed_version(&text)?;
    let version = version?;
    match semver::Version::parse(signed.trim_start_matches('v')) {
        Ok(signed) if &signed == version => None,
        _ => Some(format!(
            "the package was signed as version {signed}, not {version}, so the updater would refuse it"
        )),
    }
}

/// The version a package was signed for: the `version:` field of the signature's trusted
/// comment, a line of tab-separated fields. Older signatures carry none.
fn signed_version(signature_text: &str) -> Option<&str> {
    signature_text
        .lines()
        .find_map(|line| line.strip_prefix("trusted comment:"))?
        .split('\t')
        .find_map(|field| field.trim().strip_prefix("version:"))
}

/// The `{os}-{arch}` key of the build that is running.
pub fn current_target() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    format!("{os}-{arch}")
}

/// Check a manifest the way a release must before uploading it: every target present, every
/// link and signature well formed. `Ok` is a one-line summary, `Err` the list of problems.
pub fn check_manifest(text: &str, current: &str) -> Result<String, Vec<String>> {
    let manifest = Manifest::parse(text).map_err(|e| vec![e])?;
    let problems = manifest.problems();
    if !problems.is_empty() {
        return Err(problems);
    }
    let verdict = if manifest.is_newer_than(current) {
        "would update to it"
    } else {
        "is not older, so it would not update"
    };
    Ok(format!(
        "version {} for {}; this build ({} {current}) {verdict}",
        manifest.version,
        REQUIRED_TARGETS.join(", "),
        current_target()
    ))
}

/// `opendive-app check-manifest <latest.json>`: the release step that proves a manifest is
/// complete. Returns the exit code when the arguments asked for it, `None` otherwise.
pub fn cli(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("check-manifest") {
        return None;
    }
    let Some(path) = args.get(1) else {
        eprintln!("usage: opendive-app check-manifest <latest.json>");
        return Some(2);
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{path}: {e}");
            return Some(2);
        }
    };
    match check_manifest(&text, env!("CARGO_PKG_VERSION")) {
        Ok(line) => {
            println!("{path}: {line}");
            Some(0)
        }
        Err(problems) => {
            for problem in problems {
                eprintln!("{path}: {problem}");
            }
            Some(1)
        }
    }
}

/// Where an update stands, as the windows show it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    #[default]
    Idle,
    Checking,
    UpToDate {
        current: String,
    },
    /// A newer version exists and nothing has been downloaded (automatic updates are off).
    Available {
        version: String,
    },
    Downloading {
        version: String,
    },
    /// Downloaded and checked; waiting for a quiet moment to install.
    Ready {
        version: String,
    },
    /// In place; the next launch runs it.
    Installed {
        version: String,
    },
    Failed {
        message: String,
    },
}

impl Status {
    /// One plain line for the bar and the settings window. `None` when there is nothing to say.
    pub fn line(&self) -> Option<String> {
        Some(match self {
            Status::Idle => return None,
            Status::Checking => "Checking for updates…".into(),
            Status::UpToDate { current } => format!("OpenDive {current} is the newest version."),
            Status::Available { version } => format!("Version {version} is available."),
            Status::Downloading { version } => format!("Downloading version {version}…"),
            Status::Ready { version } => {
                if cfg!(windows) {
                    format!(
                        "Version {version} is ready. OpenDive restarts to finish once it is idle."
                    )
                } else {
                    format!("Version {version} is ready and installs once OpenDive is idle.")
                }
            }
            Status::Installed { version } => {
                format!("Version {version} is installed. It is used the next time OpenDive starts.")
            }
            Status::Failed { message } => format!("Could not update: {message}"),
        })
    }
}

/// What the app remembers about updating.
#[derive(Default)]
pub struct Slot {
    status: Mutex<Status>,
    /// A downloaded, verified package waiting to be installed.
    pending: Mutex<Option<(Update, Vec<u8>)>>,
    /// True while a check, download or install is under way.
    busy: AtomicBool,
}

impl Slot {
    pub fn status(&self) -> Status {
        self.status.lock().clone()
    }
}

fn set(app: &AppHandle, state: &Shared, status: Status) -> Status {
    *state.update.status.lock() = status.clone();
    let _ = app.emit("update", &status);
    status
}

/// A reason a person can act on.
fn plain(e: &tauri_plugin_updater::Error) -> String {
    use tauri_plugin_updater::Error as E;
    match e {
        E::Reqwest(_) | E::Network(_) => "the update server could not be reached".into(),
        E::ReleaseNotFound => "no release was found on the update server".into(),
        E::TargetNotFound(_) | E::TargetsNotFound(_) => {
            "the newest release has no package for this computer".into()
        }
        E::Minisign(_)
        | E::Base64(_)
        | E::SignatureUtf8(_)
        | E::SignedVersionMismatch { .. }
        | E::MissingSignedVersion => {
            "the download did not match its signature, so it was not installed".into()
        }
        E::FailedToDetermineExtractPath | E::BinaryNotFoundInArchive | E::InvalidUpdaterFormat => {
            "this copy of OpenDive was not installed from a release, so it cannot replace itself"
                .into()
        }
        E::Io(e) => format!("the new version could not be written ({e})"),
        other => other.to_string(),
    }
}

/// Look for a newer version. With `download`, fetch it and install it at the next quiet
/// moment; without, only report it. Never runs twice at once.
pub async fn check(app: &AppHandle, state: &Shared, download: bool) -> Status {
    if state.fake {
        // The developer switch stays off the network.
        return set(
            app,
            state,
            Status::UpToDate {
                current: app.package_info().version.to_string(),
            },
        );
    }
    if matches!(
        state.update.status(),
        Status::Installed { .. } | Status::Ready { .. }
    ) {
        install_when_idle(app, state).await;
        return state.update.status();
    }
    if state.update.busy.swap(true, Ordering::SeqCst) {
        return state.update.status();
    }
    let status = check_inner(app, state, download).await;
    state.update.busy.store(false, Ordering::SeqCst);
    if matches!(status, Status::Ready { .. }) {
        install_when_idle(app, state).await;
        return state.update.status();
    }
    status
}

async fn check_inner(app: &AppHandle, state: &Shared, download: bool) -> Status {
    set(app, state, Status::Checking);
    let updater = match app.updater() {
        Ok(u) => u,
        Err(e) => return set(app, state, Status::Failed { message: plain(&e) }),
    };
    let update = match updater.check().await {
        Ok(Some(update)) => update,
        Ok(None) => {
            return set(
                app,
                state,
                Status::UpToDate {
                    current: app.package_info().version.to_string(),
                },
            )
        }
        Err(e) => return set(app, state, Status::Failed { message: plain(&e) }),
    };
    let version = update.version.clone();
    if !download {
        return set(app, state, Status::Available { version });
    }
    set(
        app,
        state,
        Status::Downloading {
            version: version.clone(),
        },
    );
    match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => {
            *state.update.pending.lock() = Some((update, bytes));
            set(app, state, Status::Ready { version })
        }
        Err(e) => set(app, state, Status::Failed { message: plain(&e) }),
    }
}

/// True when installing now would not interrupt anything.
fn quiet(app: &AppHandle, state: &Shared) -> bool {
    if state.is_running() {
        return false;
    }
    // On Windows the installer closes and reopens the app, so wait until no window is in use.
    if cfg!(windows) {
        return !windows::any_visible(app);
    }
    true
}

/// Install the downloaded update if nothing would be interrupted. Called after a download,
/// when a session ends, and once a minute while an update is waiting.
pub async fn install_when_idle(app: &AppHandle, state: &Shared) {
    if !quiet(app, state) || state.update.busy.swap(true, Ordering::SeqCst) {
        return;
    }
    let pending = state.update.pending.lock().take();
    if let Some((update, bytes)) = pending {
        let version = update.version.clone();
        // Unpacking and swapping the app is file work: keep it off the async workers.
        let result = tauri::async_runtime::spawn_blocking(move || update.install(bytes)).await;
        match result {
            Ok(Ok(())) => {
                set(app, state, Status::Installed { version });
            }
            Ok(Err(e)) => {
                set(app, state, Status::Failed { message: plain(&e) });
            }
            Err(e) => {
                set(
                    app,
                    state,
                    Status::Failed {
                        message: e.to_string(),
                    },
                );
            }
        }
    }
    state.update.busy.store(false, Ordering::SeqCst);
}

/// Check shortly after start and then every six hours, while automatic updates are on, and
/// keep trying to install a waiting update.
pub fn schedule(app: AppHandle) {
    let state = app.state::<Shared>().inner().clone();
    if state.fake {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(8)).await;
        let mut since_check = CHECK_EVERY;
        loop {
            if since_check >= CHECK_EVERY {
                since_check = Duration::ZERO;
                if state.cfg.lock().auto_update {
                    check(&app, &state, true).await;
                }
            }
            if matches!(state.update.status(), Status::Ready { .. }) {
                install_when_idle(&app, &state).await;
            }
            let step = Duration::from_secs(60);
            tokio::time::sleep(step).await;
            since_check += step;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A manifest the release tools wrote (tools/release/manifest.mjs) for a release with
    /// stand-in packages: tools/release/test/fixtures/v0.2.0. The signatures were made with no
    /// key and verify nothing; their shape is the bundler's.
    const EXAMPLE: &str = include_str!("../release/latest.example.json");

    fn example() -> Manifest {
        Manifest::parse(EXAMPLE).unwrap()
    }

    /// The text of a `.sig` file for a package signed as `version` (or with no version, as
    /// older bundlers signed).
    fn sig(version: Option<&str>) -> String {
        use base64::Engine;
        let version = version
            .map(|v| format!("\tversion:{v}"))
            .unwrap_or_default();
        base64::engine::general_purpose::STANDARD.encode(format!("untrusted comment: signature from tauri secret key\nRUQ=\ntrusted comment: timestamp:0\tfile:x{version}\nAAAA\n"))
    }

    #[test]
    fn a_manifest_from_the_release_tools_is_complete() {
        let m = example();
        assert_eq!(m.problems(), Vec::<String>::new());
        assert_eq!(m.version().unwrap(), semver::Version::new(0, 2, 0));
        assert!(
            !m.version.starts_with('v'),
            "the tools write the version without a leading v"
        );
        for target in REQUIRED_TARGETS {
            let entry = &m.platforms[target];
            // The names the Release workflow gives the update packages.
            let file = if target.starts_with("darwin-") {
                format!("OpenDive-0.2.0-{target}.app.tar.gz")
            } else {
                format!("OpenDive-0.2.0-{target}-setup.exe")
            };
            assert_eq!(
                entry.url,
                format!("https://github.com/genclass-dev/OpenDive/releases/download/v0.2.0/{file}"),
                "{target}"
            );
        }
        // It is also exactly what the updater plugin itself accepts, and the plugin finds a
        // package in it for every target.
        let release: tauri_plugin_updater::RemoteRelease = serde_json::from_str(EXAMPLE).unwrap();
        assert_eq!(release.version, semver::Version::new(0, 2, 0));
        for target in REQUIRED_TARGETS {
            let entry = &m.platforms[target];
            assert_eq!(release.download_url(target).unwrap().as_str(), entry.url);
            assert_eq!(release.signature(target).unwrap(), &entry.signature);
        }
        // The endpoint the app polls is the one the release publishes the manifest at, on the
        // repository the package addresses name.
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            conf["plugins"]["updater"]["endpoints"],
            serde_json::json!([
                "https://github.com/genclass-dev/OpenDive/releases/latest/download/latest.json"
            ])
        );
    }

    #[test]
    fn a_signature_made_for_another_version_is_a_problem() {
        let mut m = example();
        for entry in m.platforms.values_mut() {
            entry.signature = sig(Some("0.2.0"));
        }
        assert_eq!(m.problems(), Vec::<String>::new());
        m.platforms.get_mut("windows-x86_64").unwrap().signature = sig(Some("v0.2.0"));
        m.platforms.get_mut("windows-aarch64").unwrap().signature = sig(None);
        assert_eq!(
            m.problems(),
            Vec::<String>::new(),
            "a leading v is the same version, and a signature without a version is accepted"
        );
        m.platforms.get_mut("darwin-x86_64").unwrap().signature = sig(Some("0.1.9"));
        assert_eq!(
            m.problems(),
            vec!["darwin-x86_64: the package was signed as version 0.1.9, not 0.2.0, so the updater would refuse it".to_string()]
        );
        // A manifest that writes its own version with a v still matches.
        m.version = "v0.2.0".into();
        assert_eq!(m.problems().len(), 1);
    }

    #[test]
    fn newer_means_a_higher_semantic_version() {
        let m = example();
        assert!(m.is_newer_than("0.1.0"));
        assert!(m.is_newer_than("v0.1.9"));
        assert!(!m.is_newer_than("0.2.0"));
        assert!(!m.is_newer_than("1.0.0"));
        assert!(!m.is_newer_than("not a version"));
        let pre = Manifest {
            version: "0.2.0-beta.1".into(),
            ..m.clone()
        };
        assert!(!pre.is_newer_than("0.2.0"));
        assert!(m.is_newer_than("0.2.0-beta.1"));
    }

    #[test]
    fn the_installer_specific_key_wins_over_the_plain_one() {
        let mut m = example();
        let plain = m.entry("windows", "x86_64", "nsis").unwrap().clone();
        m.platforms.insert(
            "windows-x86_64-nsis".into(),
            PlatformEntry {
                signature: "other".into(),
                url: "https://example.com/x-setup.exe".into(),
            },
        );
        assert_ne!(m.entry("windows", "x86_64", "nsis").unwrap(), &plain);
        assert_eq!(m.entry("windows", "x86_64", "msi").unwrap(), &plain);
        assert!(m.entry("linux", "x86_64", "appimage").is_none());
    }

    #[test]
    fn a_broken_manifest_says_what_is_wrong() {
        let mut m = example();
        m.version = "soon".into();
        m.platforms.remove("windows-aarch64");
        m.platforms.get_mut("darwin-aarch64").unwrap().signature =
            "https://example.com/OpenDive.app.tar.gz.sig".into();
        m.platforms.get_mut("darwin-x86_64").unwrap().url =
            "http://example.com/OpenDive.dmg".into();
        m.platforms.get_mut("windows-x86_64").unwrap().signature = " ".into();
        let problems = m.problems().join("\n");
        assert!(problems.contains("version"), "{problems}");
        assert!(
            problems.contains("no package for windows-aarch64"),
            "{problems}"
        );
        assert!(
            problems.contains("darwin-aarch64: the signature must be the contents"),
            "{problems}"
        );
        assert!(
            problems.contains("darwin-x86_64: the url must start with https://"),
            "{problems}"
        );
        assert!(
            problems.contains("darwin-x86_64: the url must point at the .app.tar.gz package"),
            "{problems}"
        );
        assert!(
            problems.contains("windows-x86_64: the signature is empty"),
            "{problems}"
        );
        assert!(Manifest::parse("{}").is_err());
    }

    #[test]
    fn the_release_check_passes_a_complete_manifest_and_lists_what_a_bad_one_lacks() {
        let good = serde_json::to_string(&example()).unwrap();
        let line = check_manifest(&good, "0.1.0").unwrap();
        assert!(
            line.contains("version 0.2.0") && line.contains("would update to it"),
            "{line}"
        );
        assert!(check_manifest(&good, "0.2.0")
            .unwrap()
            .contains("would not update"));
        assert!(check_manifest(EXAMPLE, "0.1.0").is_ok());
        let mut unsigned = example();
        for entry in unsigned.platforms.values_mut() {
            entry.signature = "<contents of the .sig file>".into();
        }
        let problems =
            check_manifest(&serde_json::to_string(&unsigned).unwrap(), "0.1.0").unwrap_err();
        assert_eq!(problems.len(), REQUIRED_TARGETS.len(), "{problems:?}");
        assert!(
            problems
                .iter()
                .all(|p| p.ends_with("the signature is not the contents of a .sig file")),
            "{problems:?}"
        );
        // A manifest with no app packages at all (a release built without the updater key).
        let mut bare = example();
        bare.platforms.clear();
        assert_eq!(
            check_manifest(&serde_json::to_string(&bare).unwrap(), "0.1.0")
                .unwrap_err()
                .len(),
            REQUIRED_TARGETS.len()
        );
        assert_eq!(check_manifest("not json", "0.1.0").unwrap_err().len(), 1);
        assert_eq!(cli(&[]), None);
        assert_eq!(cli(&["check-manifest".into()]), Some(2));
    }

    #[test]
    fn this_build_is_one_of_the_released_targets() {
        if cfg!(any(target_os = "macos", windows)) {
            assert!(REQUIRED_TARGETS.contains(&current_target().as_str()));
        }
    }

    #[test]
    fn status_lines_are_plain_and_carry_no_dash() {
        let all = [
            Status::Checking,
            Status::UpToDate {
                current: "0.1.0".into(),
            },
            Status::Available {
                version: "0.2.0".into(),
            },
            Status::Downloading {
                version: "0.2.0".into(),
            },
            Status::Ready {
                version: "0.2.0".into(),
            },
            Status::Installed {
                version: "0.2.0".into(),
            },
            Status::Failed {
                message: "the update server could not be reached".into(),
            },
        ];
        for s in &all {
            let line = s.line().unwrap();
            assert!(!line.contains('\u{2014}') && !line.is_empty(), "{line}");
        }
        assert_eq!(Status::Idle.line(), None);
        assert!(serde_json::to_string(&all[4])
            .unwrap()
            .contains("\"state\":\"ready\""));
    }
}
