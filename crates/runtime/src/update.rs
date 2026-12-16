// Self-update for the command-line program: read the release manifest, download the build for
// this computer, check it, and swap it in.
// Invariants: only an HTTPS address under this project's GitHub releases is ever downloaded; a
// download is used only if its size and SHA-256 match the manifest; the running program is
// replaced by rename, with the previous copy kept beside it; any failure leaves things as they
// were. The manifest format is documented in docs/RELEASING.md. The manifest and the packages are
// made by .github/workflows/release.yml and tools/release/manifest.mjs; the test at the end of
// this file reads a release in exactly that shape (tools/release/test/fixtures), so a change to
// a platform name, a file name or a package layout on either side fails a test.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use opendive_core::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::config_dir;

pub const MANIFEST_URL: &str =
    "https://github.com/genclass-dev/OpenDive/releases/latest/download/latest.json";
const DOWNLOAD_PREFIX: &str = "https://github.com/genclass-dev/OpenDive/releases/download/";
/// How often an automatic check may contact the network.
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
const MAX_DOWNLOAD: u64 = 200 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
struct Manifest {
    schema: u32,
    version: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    notes_url: String,
    #[serde(default)]
    cli: std::collections::BTreeMap<String, CliEntry>,
}

#[derive(Clone, Debug, Deserialize)]
struct CliEntry {
    url: String,
    sha256: String,
    size: u64,
    format: String,
}

/// A newer version that can be installed on this computer.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Available {
    pub version: String,
    pub notes: String,
    pub notes_url: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub format: String,
}

/// What a check found.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Check {
    UpToDate {
        current: String,
        latest: String,
    },
    /// A newer release exists but has no build for this kind of computer.
    NoBuild {
        latest: String,
        platform: String,
    },
    Available(Available),
}

/// Every platform a release carries a command line build for: the keys of the manifest's `cli`
/// table. The release workflow and tools/release/manifest.mjs build exactly these.
pub const PLATFORMS: [&str; 4] = [
    "darwin-aarch64",
    "darwin-x86_64",
    "windows-x86_64",
    "windows-aarch64",
];

/// The manifest's name for this computer, or `None` when no build is published for it.
pub fn platform_key() -> Option<&'static str> {
    platform_key_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn platform_key_for(os: &str, arch: &str) -> Option<&'static str> {
    let os = match os {
        "macos" => "darwin",
        "windows" => "windows",
        _ => return None,
    };
    PLATFORMS
        .iter()
        .copied()
        .find(|key| key.split_once('-') == Some((os, arch)))
}

/// The name of the program inside a package for a platform key.
fn program_name(platform: &str) -> &'static str {
    if platform.starts_with("windows-") {
        "opendive.exe"
    } else {
        "opendive"
    }
}

/// MAJOR.MINOR.PATCH as numbers. A version with anything after the patch number (a prerelease)
/// is not something to move to.
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    let mut parts = v.split('.');
    let a = parts.next()?.parse().ok()?;
    let b = parts.next()?.parse().ok()?;
    let c = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((a, b, c))
}

/// The numbers of a version that may carry a prerelease suffix (the running one may).
fn parse_running(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    parse_version(core)
}

/// Decide what a manifest means for a program at `current` on `platform`.
pub fn evaluate(manifest_json: &str, current: &str, platform: Option<&str>) -> Result<Check> {
    let m: Manifest = serde_json::from_str(manifest_json)
        .map_err(|e| Error::Os(format!("update manifest: {e}")))?;
    if m.schema != 1 {
        return Err(Error::Os(format!("update manifest has format {} and this version only reads format 1; download the new version by hand", m.schema)));
    }
    let latest = parse_version(&m.version).ok_or_else(|| {
        Error::Os(format!(
            "update manifest has an unreadable version: {}",
            m.version
        ))
    })?;
    let running = parse_running(current)
        .ok_or_else(|| Error::Os(format!("unreadable running version: {current}")))?;
    if latest <= running {
        return Ok(Check::UpToDate {
            current: current.to_string(),
            latest: m.version,
        });
    }
    let platform = platform.unwrap_or("unknown");
    let Some(entry) = m.cli.get(platform) else {
        return Ok(Check::NoBuild {
            latest: m.version,
            platform: platform.to_string(),
        });
    };
    if !entry.url.starts_with(DOWNLOAD_PREFIX) || entry.url.contains("..") {
        return Err(Error::Os(
            "update manifest points outside the project's releases; not downloading".into(),
        ));
    }
    if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Os("update manifest has no usable checksum".into()));
    }
    if entry.size == 0 || entry.size > MAX_DOWNLOAD {
        return Err(Error::Os("update manifest has an implausible size".into()));
    }
    if !matches!(entry.format.as_str(), "tar.gz" | "zip") {
        return Err(Error::Os(format!(
            "update manifest has an unknown package format: {}",
            entry.format
        )));
    }
    Ok(Check::Available(Available {
        version: m.version,
        notes: m.notes.chars().take(4000).collect(),
        notes_url: m.notes_url,
        url: entry.url.clone(),
        sha256: entry.sha256.to_ascii_lowercase(),
        size: entry.size,
        format: entry.format.clone(),
    }))
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("opendive/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| Error::Os(format!("update: {e}")))
}

/// Ask the release page whether there is a newer version.
pub async fn check(current: &str) -> Result<Check> {
    let res = client()?
        .get(MANIFEST_URL)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| Error::Os(format!("update check: {e}")))?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        // No release has been published yet.
        return Ok(Check::UpToDate {
            current: current.to_string(),
            latest: current.to_string(),
        });
    }
    if !res.status().is_success() {
        return Err(Error::Os(format!(
            "update check: the release page answered {}",
            res.status()
        )));
    }
    let text = res
        .text()
        .await
        .map_err(|e| Error::Os(format!("update check: {e}")))?;
    evaluate(&text, current, platform_key())
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Pull the `opendive` program out of a downloaded package.
pub fn extract_program(package: &[u8], format: &str) -> Result<Vec<u8>> {
    let wanted = program_name(if cfg!(windows) { "windows-" } else { "darwin-" });
    extract_named(package, format, wanted)
}

fn extract_named(package: &[u8], format: &str, wanted: &str) -> Result<Vec<u8>> {
    let is_wanted = |p: &Path| p.file_name().and_then(|n| n.to_str()) == Some(wanted);
    match format {
        "tar.gz" => {
            let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(package));
            for entry in archive
                .entries()
                .map_err(|e| Error::Os(format!("update package: {e}")))?
            {
                let entry = entry.map_err(|e| Error::Os(format!("update package: {e}")))?;
                let path = entry
                    .path()
                    .map_err(|e| Error::Os(format!("update package: {e}")))?
                    .into_owned();
                if entry.header().entry_type().is_file() && is_wanted(&path) {
                    let mut out = Vec::new();
                    entry
                        .take(MAX_DOWNLOAD)
                        .read_to_end(&mut out)
                        .map_err(|e| Error::Os(format!("update package: {e}")))?;
                    return Ok(out);
                }
            }
        }
        "zip" => {
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(package))
                .map_err(|e| Error::Os(format!("update package: {e}")))?;
            for i in 0..archive.len() {
                let file = archive
                    .by_index(i)
                    .map_err(|e| Error::Os(format!("update package: {e}")))?;
                let named = file
                    .name()
                    .map(|n| is_wanted(Path::new(n.as_ref())))
                    .unwrap_or(false);
                if file.is_file() && named {
                    let mut out = Vec::new();
                    file.take(MAX_DOWNLOAD)
                        .read_to_end(&mut out)
                        .map_err(|e| Error::Os(format!("update package: {e}")))?;
                    return Ok(out);
                }
            }
        }
        other => return Err(Error::Os(format!("unknown package format: {other}"))),
    }
    Err(Error::Os(format!(
        "the update package does not contain {wanted}"
    )))
}

/// Download and check the package, and return the new program's bytes.
pub async fn download(update: &Available) -> Result<Vec<u8>> {
    if !update.url.starts_with(DOWNLOAD_PREFIX) {
        return Err(Error::Os(
            "refusing to download from outside the project's releases".into(),
        ));
    }
    let res = client()?
        .get(&update.url)
        .send()
        .await
        .map_err(|e| Error::Os(format!("update download: {e}")))?;
    if !res.status().is_success() {
        return Err(Error::Os(format!(
            "update download: the server answered {}",
            res.status()
        )));
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|e| Error::Os(format!("update download: {e}")))?;
    verify(&bytes, update)?;
    let program = extract_program(&bytes, &update.format)?;
    if program.len() < 100_000 {
        return Err(Error::Os(
            "the update package holds a program that is too small to be real".into(),
        ));
    }
    Ok(program)
}

/// Check a downloaded package against the manifest.
pub fn verify(bytes: &[u8], update: &Available) -> Result<()> {
    if bytes.len() as u64 != update.size {
        return Err(Error::Os(format!(
            "the update is {} bytes but the release lists {}; not installing",
            bytes.len(),
            update.size
        )));
    }
    let digest = hex(&Sha256::digest(bytes));
    if digest != update.sha256 {
        return Err(Error::Os(
            "the update's checksum does not match the release; not installing".into(),
        ));
    }
    Ok(())
}

/// Put `program` in place of the running program. The old copy stays next to it with `.old`
/// added to its name until the next successful update.
pub fn install(program: &[u8]) -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .map_err(|e| Error::Os(format!("cannot find the running program: {e}")))?;
    let exe = exe.canonicalize().unwrap_or(exe);
    install_at(&exe, program)?;
    Ok(exe)
}

fn install_at(exe: &Path, program: &[u8]) -> Result<()> {
    let dir = exe
        .parent()
        .ok_or_else(|| Error::Os("the running program has no folder".into()))?;
    let name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("opendive")
        .to_string();
    let staged = dir.join(format!(".{name}.new"));
    let old = dir.join(format!("{name}.old"));
    let io = |what: &str, e: std::io::Error| {
        Error::Os(format!(
            "update: {what}: {e}. If OpenDive was installed by a package manager, update it there."
        ))
    };
    std::fs::write(&staged, program).map_err(|e| io("cannot write the new program", e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| io("cannot mark the new program as runnable", e))?;
    }
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&staged);
        return Err(io("cannot move the current program aside", e));
    }
    if let Err(e) = std::fs::rename(&staged, exe) {
        // Put the old one back.
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&staged);
        return Err(io("cannot move the new program into place", e));
    }
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
struct Stamp {
    last_check_s: u64,
}

fn stamp_path() -> PathBuf {
    config_dir().join("update-check.json")
}

fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether enough time has passed since the last automatic check. Records the attempt.
pub fn due() -> bool {
    let last = std::fs::read_to_string(stamp_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Stamp>(&t).ok())
        .map(|s| s.last_check_s)
        .unwrap_or(0);
    let now = now_s();
    if now.saturating_sub(last) < CHECK_EVERY.as_secs() {
        return false;
    }
    let _ = std::fs::create_dir_all(config_dir());
    let _ = std::fs::write(
        stamp_path(),
        serde_json::to_string(&Stamp { last_check_s: now }).unwrap_or_default(),
    );
    true
}

/// Check, download and install in one go. Returns the version installed, if any.
pub async fn update_now(current: &str) -> Result<Option<String>> {
    match check(current).await? {
        Check::Available(u) => {
            let program = download(&u).await?;
            install(&program)?;
            Ok(Some(u.version))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str, url: &str, sha: &str) -> String {
        format!(
            r#"{{"schema":1,"version":"{version}","tag":"v{version}","notes":"Faster settle.","notes_url":"https://github.com/genclass-dev/OpenDive/releases/tag/v{version}","platforms":{{}},"cli":{{"darwin-aarch64":{{"url":"{url}","sha256":"{sha}","size":1234,"format":"tar.gz","os_signed":false}}}}}}"#
        )
    }

    const GOOD_URL: &str = "https://github.com/genclass-dev/OpenDive/releases/download/v0.2.0/opendive-0.2.0-darwin-aarch64.tar.gz";
    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn newer_version_with_a_build_is_available() {
        match evaluate(
            &manifest("0.2.0", GOOD_URL, SHA),
            "0.1.0",
            Some("darwin-aarch64"),
        )
        .unwrap()
        {
            Check::Available(u) => {
                assert_eq!(u.version, "0.2.0");
                assert_eq!(u.size, 1234);
                assert_eq!(u.format, "tar.gz");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn same_or_older_is_up_to_date_and_prereleases_are_never_taken() {
        assert!(matches!(
            evaluate(
                &manifest("0.1.0", GOOD_URL, SHA),
                "0.1.0",
                Some("darwin-aarch64")
            )
            .unwrap(),
            Check::UpToDate { .. }
        ));
        assert!(matches!(
            evaluate(
                &manifest("0.1.0", GOOD_URL, SHA),
                "0.3.1",
                Some("darwin-aarch64")
            )
            .unwrap(),
            Check::UpToDate { .. }
        ));
        assert!(evaluate(
            &manifest("0.2.0-beta.1", GOOD_URL, SHA),
            "0.1.0",
            Some("darwin-aarch64")
        )
        .is_err());
        // A running prerelease moves to the release with the same numbers or higher.
        assert!(matches!(
            evaluate(
                &manifest("0.2.0", GOOD_URL, SHA),
                "0.2.0-beta.1",
                Some("darwin-aarch64")
            )
            .unwrap(),
            Check::UpToDate { .. }
        ));
    }

    #[test]
    fn no_build_for_this_computer_is_said_plainly() {
        assert_eq!(
            evaluate(
                &manifest("0.2.0", GOOD_URL, SHA),
                "0.1.0",
                Some("windows-aarch64")
            )
            .unwrap(),
            Check::NoBuild {
                latest: "0.2.0".into(),
                platform: "windows-aarch64".into()
            }
        );
    }

    #[test]
    fn only_this_projects_releases_are_ever_downloaded() {
        for bad in [
            "https://example.com/opendive.tar.gz",
            "http://github.com/genclass-dev/OpenDive/releases/download/v0.2.0/x.tar.gz",
            "https://github.com/someone-else/OpenDive/releases/download/v0.2.0/x.tar.gz",
            "https://github.com/genclass-dev/OpenDive/releases/download/../../../evil/x.tar.gz",
        ] {
            assert!(
                evaluate(
                    &manifest("0.2.0", bad, SHA),
                    "0.1.0",
                    Some("darwin-aarch64")
                )
                .is_err(),
                "{bad}"
            );
        }
        assert!(evaluate(
            &manifest("0.2.0", GOOD_URL, "abc"),
            "0.1.0",
            Some("darwin-aarch64")
        )
        .is_err());
        assert!(evaluate(
            &manifest("0.2.0", GOOD_URL, SHA).replace("\"schema\":1", "\"schema\":2"),
            "0.1.0",
            Some("darwin-aarch64")
        )
        .is_err());
    }

    #[test]
    fn a_package_is_checked_unpacked_and_swapped_in() {
        // A tar.gz holding the program inside a folder. The release workflow puts the program
        // at the root (see the test below); a package that wraps it in a folder is read too.
        let program = vec![7u8; 4096];
        let mut tarball = Vec::new();
        {
            let gz = flate2::write::GzEncoder::new(&mut tarball, flate2::Compression::default());
            let mut b = tar::Builder::new(gz);
            let mut h = tar::Header::new_gnu();
            h.set_size(program.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, "opendive-0.2.0/opendive", program.as_slice())
                .unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_size(3);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, "opendive-0.2.0/LICENSE", &b"MIT"[..])
                .unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        let good = Available {
            version: "0.2.0".into(),
            notes: String::new(),
            notes_url: String::new(),
            url: GOOD_URL.into(),
            sha256: hex(&Sha256::digest(&tarball)),
            size: tarball.len() as u64,
            format: "tar.gz".into(),
        };
        verify(&tarball, &good).unwrap();
        assert!(verify(
            &tarball,
            &Available {
                sha256: SHA.into(),
                ..good.clone()
            }
        )
        .is_err());
        assert!(verify(
            &tarball,
            &Available {
                size: good.size + 1,
                ..good.clone()
            }
        )
        .is_err());
        assert_eq!(
            extract_named(&tarball, "tar.gz", "opendive").unwrap(),
            program
        );
        assert!(extract_named(&tarball, "tar.gz", "something-else").is_err());

        let dir = std::env::temp_dir().join(format!("opendive-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("opendive");
        std::fs::write(&exe, b"old").unwrap();
        install_at(&exe, &program).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), program);
        assert_eq!(std::fs::read(dir.join("opendive.old")).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_computer_this_can_run_on_has_a_platform_key() {
        assert_eq!(platform_key_for("macos", "aarch64"), Some("darwin-aarch64"));
        assert_eq!(platform_key_for("macos", "x86_64"), Some("darwin-x86_64"));
        assert_eq!(
            platform_key_for("windows", "x86_64"),
            Some("windows-x86_64")
        );
        assert_eq!(
            platform_key_for("windows", "aarch64"),
            Some("windows-aarch64")
        );
        assert_eq!(platform_key_for("linux", "x86_64"), None);
        assert_eq!(platform_key_for("macos", "riscv64"), None);
        if cfg!(any(target_os = "macos", windows)) {
            assert!(PLATFORMS.contains(&platform_key().unwrap()));
        }
    }

    /// The folder of a release as the Release workflow publishes it, with stand-in programs:
    /// tools/release/test/fixtures/v0.2.0 (its README says how it was made). To check the files
    /// of a real release instead, download them into a folder and name it in
    /// OPENDIVE_RELEASE_DIR.
    fn release_dir() -> std::path::PathBuf {
        match std::env::var_os("OPENDIVE_RELEASE_DIR") {
            Some(dir) => dir.into(),
            None => Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tools/release/test/fixtures/v0.2.0"),
        }
    }

    #[test]
    fn a_release_made_by_the_release_tools_updates_every_platform() {
        let dir = release_dir();
        let manifest = std::fs::read_to_string(dir.join("latest.json"))
            .unwrap_or_else(|e| panic!("{}: {e}", dir.join("latest.json").display()));
        let version = serde_json::from_str::<Manifest>(&manifest).unwrap().version;
        assert!(
            !version.starts_with('v') && parse_version(&version).is_some(),
            "the manifest version is MAJOR.MINOR.PATCH without a leading v: {version}"
        );

        for platform in PLATFORMS {
            // An older copy on this platform is offered the release.
            let update = match evaluate(&manifest, "0.0.1", Some(platform)).unwrap() {
                Check::Available(update) => update,
                other => panic!("{platform}: {other:?}"),
            };
            assert_eq!(update.version, version);

            // The address is under this project's release downloads and names the package the
            // workflow uploads for this platform.
            let format = if platform.starts_with("windows-") {
                "zip"
            } else {
                "tar.gz"
            };
            assert_eq!(update.format, format, "{platform}");
            let file = format!("opendive-{version}-{platform}.{format}");
            assert_eq!(
                update.url,
                format!("{DOWNLOAD_PREFIX}v{version}/{file}"),
                "{platform}"
            );

            // The package on disk is the one the manifest describes, and the program is in it
            // where the workflow puts it.
            let package = std::fs::read(dir.join(&file))
                .unwrap_or_else(|e| panic!("{}: {e}", dir.join(&file).display()));
            verify(&package, &update).unwrap_or_else(|e| panic!("{platform}: {e}"));
            let program = extract_named(&package, &update.format, program_name(platform))
                .unwrap_or_else(|e| panic!("{platform}: {e}"));
            assert!(!program.is_empty(), "{platform}");
            if platform_key() == Some(platform) {
                assert_eq!(extract_program(&package, &update.format).unwrap(), program);
            }

            // A copy that already runs this version, or a newer one, is left alone.
            assert!(matches!(
                evaluate(&manifest, &version, Some(platform)).unwrap(),
                Check::UpToDate { .. }
            ));
        }

        // A changed byte anywhere in a package is caught before anything is unpacked.
        let key = PLATFORMS[0];
        let Check::Available(update) = evaluate(&manifest, "0.0.1", Some(key)).unwrap() else {
            panic!("no update for {key}");
        };
        let mut package =
            std::fs::read(dir.join(format!("opendive-{version}-{key}.tar.gz"))).unwrap();
        let last = package.len() - 1;
        package[last] ^= 1;
        assert!(verify(&package, &update).is_err());

        // A computer no build is made for is told so, not handed another platform's package.
        assert!(matches!(
            evaluate(&manifest, "0.0.1", Some("linux-x86_64")).unwrap(),
            Check::NoBuild { .. }
        ));
    }
}
