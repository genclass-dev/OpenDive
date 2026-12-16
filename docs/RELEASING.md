# Checks and releases

Three workflows live in `.github/workflows/`:

| Workflow | Runs on | Does |
|---|---|---|
| `ci.yml` (CI) | every pull request, every push to `main`, the merge queue, by hand, and from `parity.yml` | the gate every change passes |
| `release.yml` (Release) | a pushed tag `v*`, or by hand for an existing tag | builds, packages, attests and publishes a release |
| `parity.yml` (Parity) | every two hours, by hand | watches Skydive's public notes and brings changes over ([PARITY.md](PARITY.md)) |

Every third-party action is pinned to a commit (the version is in the comment beside it) and
every runner label is a fixed version, never `-latest`. `tools/parity/test/workflows.test.mjs`
fails CI if a workflow breaks either rule, pastes an expression into a script, or reads a secret
this document does not list. `tools/release/test/release.test.mjs` fails CI if the Release
workflow, the release tools, the two programs that update themselves and this document stop
agreeing on a file name, a platform or an address.

## CI

| Job | Runner | What it runs |
|---|---|---|
| `lint` | `ubuntu-26.04` | `cargo fmt --all --check`; `cargo clippy --workspace --exclude opendive-app --all-targets --locked -- -D warnings` |
| `test` | `ubuntu-26.04` | `cargo test --workspace --exclude opendive-app --locked`: the core, the model providers, the runtime, the overlay's rasteriser, the command line program and the fake backend |
| `tools` | `ubuntu-26.04` | `node --test` on the watcher, the parity tools and the release tools |
| `windows-check` | `ubuntu-26.04` | `cargo check --workspace --all-targets --locked` for `x86_64-pc-windows-msvc` and for `aarch64-pc-windows-msvc` |
| `native` | `macos-26`, `macos-15`, `windows-2025`, `windows-11-arm` | `cargo build`, `cargo clippy -D warnings` and `cargo test` for the whole workspace, on the real system; a type-check for `x86_64-apple-darwin` on `macos-26`; then the smoke test of the built program (`tools/ci/smoke.sh --doctor` on macOS, `tools/ci/smoke.ps1` on Windows) |
| `live-windows` | `windows-2025` | `tools/ci/live-windows.ps1`: the built program reads a real window, types into it and presses its buttons with a scripted model (not on `windows-11-arm`, whose hosted image keeps a sign-in window in front); its readings and timings are kept as the artifact `live-desktop-<runner>` |
| `gate` | `ubuntu-26.04` | fails unless `lint`, `test`, `tools`, `windows-check` and `native` all succeeded; it does not wait for `live-windows` |

`gate` is the one check to require in branch protection. Rust is pinned to 1.100.1 in one place,
`.github/actions/prepare/action.yml`; raise it there. Warnings are errors everywhere
(`RUSTFLAGS=-D warnings`). The build cache is written only by pushes to `main`.

The desktop app crate (`opendive-app`) is left out of the two Linux jobs only: its window
toolkit needs system packages on Linux that the product never ships with. It is type-checked for
both Windows targets on Linux and built and tested on the macOS and Windows runners.

The smoke test runs the program that was just built, with a fresh settings folder: `--version`,
`models`, `bench --floor` (every scripted practice task must pass) and `update --check`. The
last one asks GitHub's release page, so the `native` job needs the network; it gets three tries.
On macOS the smoke test also runs `opendive doctor --no-model`, which reads the frontmost window
and changes nothing. It passes with the permissions on or off, as long as the doctor ends by
itself and its words match its exit code.

`live-windows` is the one job in which the program drives a real window. `gate` does not wait
for it yet: it has not passed on a hosted runner, and until it has, a red result may be the
runner's desktop and not the product. A failure still turns the run red and shows as a check of
its own on a pull request, and a parity run stops on it, because `parity.yml` waits for every
job of `ci.yml`. Once the job is reliably green, add it to the `needs` list of `gate` in
`ci.yml` and to the same list in `tools/parity/test/workflows.test.mjs`.

What hosted CI cannot show: no job drives a real window on macOS, no job answers a permission
prompt, and no person is at the keyboard. Tests that need a permission prompt, a display at a
known scale or real input on a Mac must skip themselves there, and those paths are only proven
on a real machine.

### When the Windows type-check breaks

`cargo check` needs no linker and no Windows SDK, which is why it can run on Linux in minutes.
The one native tool it needs is `llvm-rc`: the desktop app's build script compiles a Windows
resource file even for a type-check, and fails with `NotAttempted("llvm-rc")` without it. The
prepare action puts `llvm-rc` on the path (it installs the `llvm` package if the runner has
none). To run the same check on your own machine, have `llvm-rc` on your path too.

It stops being enough the day a dependency compiles C or C++ for Windows in a build script. If
that happens, change the step in `windows-check` to `cargo xwin check` (install `cargo-xwin`
pinned to a version, and cache the SDK it downloads), or drop that target from the matrix and
rely on the `native` Windows jobs.

## Cutting a release by hand

```text
node tools/release/version.mjs set 0.2.0      # writes Cargo.toml and Cargo.lock
git commit -am "Release v0.2.0"               # through a pull request if main is protected
git tag -a v0.2.0 -m "OpenDive 0.2.0"         # on the merged commit
git push origin v0.2.0
```

The tag must be `vMAJOR.MINOR.PATCH` (or `vMAJOR.MINOR.PATCH-something` for a prerelease) and
must equal the version in `Cargo.toml` at that commit; otherwise the workflow stops before
building anything. A prerelease is published as a prerelease and never becomes "latest", so
installed copies do not move to it.

Releases made by the parity workflow are the same thing, started for you: it raises the patch
version, tags, and starts `release.yml` for the tag ([PARITY.md](PARITY.md)).

To rebuild a release whose run failed half-way, run the Release workflow by hand with the tag.
If the release already exists its files are replaced, so only do that for a release nobody has
downloaded yet.

### The first release

`Cargo.toml` already says 0.1.0, so the first release is the tag `v0.1.0` on `main`; nothing
needs to be bumped. No secret is required for it to succeed. Decide one thing before pushing the
tag: whether the desktop app is in it. It is built only when the secret
`TAURI_SIGNING_PRIVATE_KEY` is set (see "Signing"). With that one secret and nothing else, the
release carries the command line packages for all four platforms, the desktop app for all four,
`latest.json` and `SHA256SUMS`, all without an Apple or Microsoft code signature. Read "What an
unsigned build means for the person installing" before announcing it, and put its short version
in the release notes.

## What a release contains

| File | What |
|---|---|
| `opendive-<version>-darwin-aarch64.tar.gz` | the `opendive` command line program for Apple silicon Macs, with `LICENSE` |
| `opendive-<version>-darwin-x86_64.tar.gz` | the `opendive` command line program for Intel Macs, with `LICENSE` |
| `opendive-<version>-windows-x86_64.zip` | `opendive.exe` for 64-bit Intel/AMD Windows, with `LICENSE.txt` |
| `opendive-<version>-windows-aarch64.zip` | `opendive.exe` for Windows on Arm, with `LICENSE.txt` |
| `OpenDive-<version>-<platform>.app.tar.gz` and `.sig` | the desktop app's update bundle for macOS, and its updater signature |
| `OpenDive-<version>-<platform>.dmg` | the desktop app's disk image for a first install on macOS |
| `OpenDive-<version>-<platform>-setup.exe` and `.sig` | the desktop app's installer for Windows (also its update bundle), and its updater signature |
| `latest.json` | the update manifest (below) |
| `latest.json.sig` | Ed25519 signature of `latest.json`, when `UPDATE_SIGNING_KEY` is set |
| `SHA256SUMS` | SHA-256 of every file above, in `sha256sum` format |

`<platform>` is one of `darwin-aarch64`, `darwin-x86_64`, `windows-x86_64` and
`windows-aarch64`, and `<version>` has no leading `v` (the tag has one). In each command line
package the program and the licence are at the root of the archive, not in a folder. These names
and that layout are what installed copies look for, so they change only together with
`crates/runtime/src/update.rs`, `tools/release/manifest.mjs` and the test files in
`tools/release/test/fixtures/`.

Each program is built on its own system: macOS on `macos-26`, Windows x64 on `windows-2025`,
Windows arm64 on `windows-11-arm`. The two Intel Mac builds (command line program and app) are
made on the same Apple silicon runner; they are compiled there but never started, so an Intel
Mac is the one platform no test runs on. The Windows programs link the C runtime statically, so
they run on a clean Windows install. The desktop app rows exist only when the updater key is
configured (see "Signing").

Every file is covered by a build provenance attestation (SLSA, signed through GitHub's Sigstore
instance) that ties it to this repository, the workflow file and the commit.

## The update manifest: `latest.json`

Installed copies learn about a new version from one small file at a fixed address:

```text
https://github.com/<owner>/<repo>/releases/latest/download/latest.json
```

GitHub redirects that address to the newest release that is not a prerelease and not a draft.
Both programs read it: the desktop app (`plugins.updater.endpoints` in
`crates/app/tauri.conf.json`) and the command line program (`MANIFEST_URL` in
`crates/runtime/src/update.rs`).

```json
{
  "schema": 1,
  "version": "0.1.1",
  "tag": "v0.1.1",
  "pub_date": "2026-12-15T20:00:00Z",
  "notes": "What changed, as plain text or Markdown, at most 4000 characters.",
  "notes_url": "https://github.com/<owner>/<repo>/releases/tag/v0.1.1",
  "platforms": {
    "darwin-aarch64": {
      "url": "https://github.com/<owner>/<repo>/releases/download/v0.1.1/OpenDive-0.1.1-darwin-aarch64.app.tar.gz",
      "signature": "<the contents of the bundle's .sig file>",
      "sha256": "<64 hex digits>",
      "size": 12345678
    }
  },
  "cli": {
    "darwin-aarch64": {
      "url": "https://github.com/<owner>/<repo>/releases/download/v0.1.1/opendive-0.1.1-darwin-aarch64.tar.gz",
      "sha256": "<64 hex digits>",
      "size": 2345678,
      "format": "tar.gz",
      "os_signed": false
    }
  }
}
```

| Field | Meaning |
|---|---|
| `schema` | format number. A reader that sees a number it does not know must not update. Adding fields does not raise it; changing or removing one does |
| `version` | the release's version, without the leading `v`. Update when it is higher than the running version by semantic-version order |
| `tag` | the git tag |
| `pub_date` | when the release was published, RFC 3339, UTC |
| `notes`, `notes_url` | what changed, and where to read it in full. Show `notes` as text; never run or render it as HTML |
| `platforms` | **desktop app.** One entry per platform that has an update bundle: `darwin-aarch64`, `darwin-x86_64`, `windows-x86_64`, `windows-aarch64`. This table, with `version`, `notes` and `pub_date`, is the static format the app's updater reads: `url` is the bundle, `signature` is the updater signature that the app checks against the public key compiled into it. `sha256` and `size` are extra |
| `cli` | **command line program.** One entry per packaged platform: `darwin-aarch64`, `darwin-x86_64`, `windows-x86_64`, `windows-aarch64`. `url` is the package, `sha256` and `size` are checked before it is unpacked, `format` is `tar.gz` or `zip`; `os_signed` says whether the program inside carries a Developer ID or Authenticode signature |

Rules for a reader:

1. Fetch the manifest over HTTPS with a timeout; on any failure do nothing and try again later.
   Poll no more often than every few hours.
2. If `schema` is not 1, or `version` is not higher than the running version, stop.
3. Take the entry for the running platform. No entry means there is no update for this platform
   in this release: say so plainly, do not fall back to another platform.
4. Accept only an `https://github.com/<owner>/<repo>/releases/download/` address. Download to a
   temporary file, check the size and the SHA-256 (and, for the desktop app, the updater
   signature) before touching the installed copy. A mismatch means the download is thrown away.
5. Replace the installed copy only when nothing is running that it would interrupt, and keep the
   old copy until the new one has started once.

The command line program reads the `cli` table: `opendive update` on request, and a check in the
background at most every six hours during a run unless `auto_update = false`
(`crates/runtime/src/update.rs`). It downloads only from this repository's releases, checks the
size and the SHA-256, takes the file named `opendive` (or `opendive.exe`) out of the package
and swaps it in for the next run, keeping the previous copy beside the new one. The desktop
app's updater takes its entry from `platforms` and checks the updater signature instead.

A reader that wants more than HTTPS and a checksum can also check `latest.json.sig` against the
project's Ed25519 public key before trusting the manifest:

```text
base64 -d latest.json.sig > latest.sig.bin
openssl pkeyutl -verify -pubin -inkey opendive-update-public.pem -rawin -in latest.json -sigfile latest.sig.bin
```

**One manifest, two programs.** The app and the command line program share `version`. A release
that was built without the updater key has an empty `platforms` table; the desktop app then
reports that the newest release has no package for this computer instead of updating. Configure
the updater key before the first release the desktop app should follow.

**What the workflow checks before it publishes.** The app's bundler writes the version it built
into each updater signature, and an installed app refuses a bundle that was signed for another
version than the manifest's, or with another key than the one compiled into it. So the publish
job checks every bundle against the `pubkey` in `crates/app/tauri.conf.json` and against the
release's version (`tools/release/manifest.mjs --tauri-conf`), and stops without publishing if
one fails. To check a manifest for what the desktop app needs (all four platforms, each with an
address and a signature made for the manifest's version), on any machine and without opening a
window:

```text
opendive-app check-manifest latest.json
```

The desktop app's own side of a release (its updater key, the names the bundler gives its
files, and building it by hand when the workflow cannot be used) is in
[crates/app/RELEASE.md](../crates/app/RELEASE.md).

## Checking a download

```text
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify opendive-0.1.1-darwin-aarch64.tar.gz --repo <owner>/<repo>
```

The first proves the file is the one the release lists. The second proves it was built by this
repository's Release workflow from the tagged commit.

## Signing

Every signing step is skipped, with a notice in the run that says which secrets are missing,
when its secrets are not set. An unsigned release is still published; `os_signed` in the
manifest and the notices say what it lacks, and the next section says what that means for the
people installing it.

| Purpose | Secrets and variables | Without them |
|---|---|---|
| macOS code signature | secrets `MACOS_CERTIFICATE_P12_BASE64` (a Developer ID Application certificate with its key, exported as .p12, base64-encoded), `MACOS_CERTIFICATE_PASSWORD`, `MACOS_SIGNING_IDENTITY` (for example `Developer ID Application: Name (TEAMID)`) | the macOS command line programs carry no Developer ID signature, and the desktop app is signed ad hoc (sealed, but by nobody); macOS refuses to open a downloaded copy until the person allows it |
| macOS notarisation | secrets `APPLE_API_KEY_P8` (the App Store Connect API key file's contents), `APPLE_API_KEY_ID`, `APPLE_API_ISSUER_ID` | signed but not notarised |
| Windows code signature (Azure Artifact Signing) | secrets `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID` (an app registration with a federated credential for this repository, holding the signer role on the certificate profile); variables `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_SIGNING_PROFILE` | `opendive.exe` is unsigned; Windows warns before running a downloaded copy |
| Desktop app update bundles | secret `TAURI_SIGNING_PRIVATE_KEY` (the updater's private key; its public half must be the `pubkey` in `crates/app/tauri.conf.json`), and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` if the key has one | no desktop app is built at all (no installer, no disk image, no update bundle); `platforms` is empty |
| Manifest signature | secret `UPDATE_SIGNING_KEY` (an Ed25519 private key in PEM form: `openssl genpkey -algorithm ed25519`) | no `latest.json.sig` |

Notes:

- The command line program for macOS is a bare program, so a notarisation ticket cannot be
  stapled to it; macOS looks the ticket up online the first time it runs.
- The Windows sign-in uses GitHub's identity token (OIDC), so no Azure password is stored.
- The updater key pair is yours to make (`npx @tauri-apps/cli signer generate`). Keep the
  private key only in the secret. Losing it means installed desktop apps can never update again;
  changing it means the same for every copy built with the old public key. If the secret holds
  another key than the one whose public half is in `crates/app/tauri.conf.json`, the publish job
  stops and nothing is published.
- The desktop app on macOS is signed and notarised by the app's bundler with the same
  certificate and notarisation secrets as the command line program. Without the certificate it
  is signed ad hoc and the notarisation secrets are not used.
- The desktop app's Windows installer is signed for the updater but not with Authenticode by
  this workflow. That needs a `signCommand` in the app's bundle configuration, because the
  installer must be signed before its updater signature is made.
- Secrets reach a step only through its environment and are never printed. Key files are
  written to the runner's temporary directory and removed in the same job.

## What an unsigned build means for the person installing

A release made without an Apple Developer ID certificate and without a Windows code-signing
certificate is complete and works. What is missing is the operating system's proof of who made
it, so both systems put a warning in front of the person, and they have to choose to go on.
Say so where people download it. What they will meet:

**macOS, the desktop app (`.dmg`).** The app is signed ad hoc and not notarised. After a
download with a browser, the first time it is opened macOS says it could not check the app for
malicious software and does not open it. The person opens System Settings, Privacy & Security,
and presses "Open Anyway" beside OpenDive's name, once. macOS also ties the Accessibility,
Screen Recording and Microphone permissions to the app's signature, and an ad hoc signature is
different in every build, so after each update the app asks for them again (sometimes the old
OpenDive entry has to be removed from the list first).

**macOS, the command line program (`.tar.gz`).** Not signed with a Developer ID and not
notarised. If macOS refuses to run a copy that came through a browser, the same "Open Anyway"
button allows it, or the person removes the download mark themselves:
`xattr -d com.apple.quarantine opendive`. A copy fetched with `curl` carries no such mark. Its
permissions are granted to the terminal it is run from, so an update does not ask for them
again.

**Windows, `opendive.exe` and the installer (`-setup.exe`).** Neither carries an Authenticode
signature. Microsoft Defender SmartScreen shows "Windows protected your PC" the first time a
downloaded copy is run; the person presses "More info" and then "Run anyway". The installer
shows "Unknown publisher". On a PC where Smart App Control is on, or where the company blocks
unsigned programs, there is no such button and the build cannot be run there.

What an unsigned build still gives everyone:

- `SHA256SUMS` and the build provenance attestation: anyone can check that a file is the one the
  Release workflow built from the tagged commit ("Checking a download").
- Updates stay safe without the operating system's help. The desktop app installs only a bundle
  signed with the project's updater key, which has nothing to do with Apple or Microsoft. The
  command line program downloads only from this repository's releases and checks the size and
  SHA-256 from `latest.json`.

Signing later needs no change for the people who already installed: once the secrets in the
table above are set, the next release is signed and `os_signed` turns true. A signed and
notarised macOS build opens without the warning, and its first update asks for the permissions
one last time. On Windows the command line program is then signed; the desktop app's installer
still is not (see the notes under "Signing").

## What has and has not been run

The workflows are checked by a YAML parser and by `tools/parity/test/workflows.test.mjs`. The
signing steps need real certificates and are the part most likely to need adjusting.
