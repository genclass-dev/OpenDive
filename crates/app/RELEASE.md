# Releasing the OpenDive app

The app updates itself from GitHub Releases. Every installed copy reads

```
https://github.com/genclass-dev/OpenDive/releases/latest/download/latest.json
```

so a release is not done until `latest.json` and the four signed update packages it points at
are attached to the newest published release. GitHub's `latest` skips drafts and pre-releases.

The Release workflow (`.github/workflows/release.yml`) does all of this when a tag `v<version>`
is pushed: it builds the four targets, signs the update packages, gives the files their release
names, writes `latest.json`, checks it and publishes. [docs/RELEASING.md](../../docs/RELEASING.md)
describes the workflow, every file of a release and every secret. This page is the part that is
about the app: the signing key, the file names, the check, and how to do it by hand when the
workflow cannot be used.

## The signing key

Update packages are signed with a minisign key pair made by `cargo tauri signer generate`.

- The public half is in `tauri.conf.json` (`plugins.updater.pubkey`). The app refuses any
  package whose signature does not match it.
- The private half is held outside this repository. It is never committed and never pasted into
  a file here. The build reads it from the environment:

  | variable | value |
  |---|---|
  | `TAURI_SIGNING_PRIVATE_KEY` | the private key (its text, or the path of the key file) |
  | `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | its password, if it has one |

  In CI these are repository secrets of the same names. Without `TAURI_SIGNING_PRIVATE_KEY` the
  workflow builds no app and says so in the run. A build by hand stops without it, because
  `bundle.createUpdaterArtifacts` is on.

The secret must be the private half of the `pubkey` in `tauri.conf.json`. The bundler only
prints a warning when it is another key, and every installed copy would then refuse the update.
So the workflow's last job checks each update package against that public key before anything
is published, and stops if one does not match
(`node tools/release/manifest.mjs ... --tauri-conf crates/app/tauri.conf.json`).

Losing the private key means no installed copy can ever update again. Replacing the public key
has the same effect for every copy already installed.

## Version

The version is the workspace version in the root `Cargo.toml` (`tauri.conf.json` has no version
of its own). Bump it, tag the commit `v<version>`, and build from that tag. The tag has a leading
`v`; the version in `latest.json` and in the file names has none.

The bundler writes the version into each package's signature, and the updater refuses a package
that was signed for another version than the one `latest.json` gives. Never edit the version in
a `latest.json` by hand, and never reuse a package from another build.

## What is built and what it is called

Each target is built on its own system: the two macOS targets on a Mac, the two Windows targets
on Windows. `<platform>` is the key the updater looks up in `latest.json`.

| target | `<platform>` | the bundler writes, under `target/<target>/release/bundle/` | on the release |
|---|---|---|---|
| `aarch64-apple-darwin` | `darwin-aarch64` | `macos/OpenDive.app.tar.gz` and its `.sig` | `OpenDive-<version>-<platform>.app.tar.gz` and its `.sig` |
| | | `dmg/OpenDive_<version>_aarch64.dmg` | `OpenDive-<version>-<platform>.dmg` |
| `x86_64-apple-darwin` | `darwin-x86_64` | `macos/OpenDive.app.tar.gz` and its `.sig` | `OpenDive-<version>-<platform>.app.tar.gz` and its `.sig` |
| | | `dmg/OpenDive_<version>_x64.dmg` | `OpenDive-<version>-<platform>.dmg` |
| `x86_64-pc-windows-msvc` | `windows-x86_64` | `nsis/OpenDive_<version>_x64-setup.exe` and its `.sig` | `OpenDive-<version>-<platform>-setup.exe` and its `.sig` |
| `aarch64-pc-windows-msvc` | `windows-aarch64` | `nsis/OpenDive_<version>_arm64-setup.exe` and its `.sig` | `OpenDive-<version>-<platform>-setup.exe` and its `.sig` |

So version 0.2.0 for a Mac with Apple silicon is `OpenDive-0.2.0-darwin-aarch64.app.tar.gz`.
Both macOS builds call their update package `OpenDive.app.tar.gz`, which is why the files are
renamed. Renaming does not change a signature: it signs the file's contents, not its name.

The `.app.tar.gz` and the `-setup.exe` are what the updater downloads. The `.dmg` files are for
people installing OpenDive the first time on a Mac; the updater never reads them. On Windows the
`-setup.exe` is both the first install and the update.

### macOS signing

With a Developer ID certificate the bundler signs and notarises the app (it reads
`APPLE_SIGNING_IDENTITY`, `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, and for notarising
either `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` or `APPLE_API_KEY`, `APPLE_API_ISSUER`,
`APPLE_API_KEY_PATH`; the workflow fills these from the secrets listed in docs/RELEASING.md).

Without a certificate the workflow sets `APPLE_SIGNING_IDENTITY` to `-`, which signs the app ad
hoc: no certificate is involved, the signature only seals the bundle. Such a build works, with
two costs for the people using it. macOS refuses to open a downloaded copy until they allow it
in System Settings. And macOS ties the Accessibility, Screen Recording and Microphone grants to
the app's signature, so after every update they have to grant them again.
docs/RELEASING.md says this in the words to give to users.

`Entitlements.plist` (microphone) and `Info.plist` (no Dock icon, the microphone sentence) are
picked up by the bundler by themselves.

## latest.json

`release/latest.example.json` is a real one: the release tools wrote it for a release made of
stand-in files (`tools/release/test/fixtures/`), and a test fails if the tools stop writing
exactly that. The updater needs:

- `version`: the new version, for example `0.2.0`. An installed copy updates only when this is
  higher than its own.
- `platforms`: one entry for each of `darwin-aarch64`, `darwin-x86_64`, `windows-x86_64` and
  `windows-aarch64`. Each entry has
  - `url`: the https address of the update package on this release,
    `https://github.com/genclass-dev/OpenDive/releases/download/v<version>/<file>`,
  - `signature`: the whole text inside the matching `.sig` file. Not its address, not its name.

`notes` and `pub_date` (RFC 3339) are optional. The other fields (`schema`, `tag`, `notes_url`,
`cli`, and `sha256` and `size` in each entry) are not read by the app's updater; `cli` is the
table the `opendive` command line program updates itself from.

Check a manifest with the app itself. This opens no window:

```
opendive-app check-manifest latest.json
```

It exits with 0 when all four targets are present with a well-formed address and a signature
made for the manifest's version, and otherwise lists what is wrong. It does not have the
packages, so it cannot tell whether a signature belongs to its package. The release tools check
that against the public key before they write the manifest, and the updater checks it again
when it downloads.

## By hand

Only when the workflow cannot be used. From the tag, on each system, in `crates/app`:

```
cargo tauri build --target aarch64-apple-darwin
cargo tauri build --target x86_64-apple-darwin
cargo tauri build --target x86_64-pc-windows-msvc
cargo tauri build --target aarch64-pc-windows-msvc
```

1. Copy each update package, its `.sig` and each `.dmg` into one folder under the release names
   in the table above.
2. Put the four command line packages of the same version in that folder too. Both programs
   read the same `latest.json`, and the tool refuses to write one without them.
3. Write the manifest and the checksums, then check the manifest:

   ```
   node tools/release/manifest.mjs --dist <folder> --version <version> --repo genclass-dev/OpenDive \
     --pub-date <now, like 2027-01-15T12:00:00Z> --notes-file <notes> --tauri-conf crates/app/tauri.conf.json
   opendive-app check-manifest <folder>/latest.json
   ```

4. Create the release as a draft, attach every file in the folder, then publish it.

Publishing last matters: the moment a release is the latest one, installed copies start asking
it for `latest.json`.

## What installed copies do

With "Update automatically" on (the default) a copy checks eight seconds after it starts and
every six hours after that, downloads in the background, and installs when no task is running.
On macOS the new version is used the next time OpenDive starts. On Windows the installer runs
quietly and restarts OpenDive, so it waits until none of OpenDive's windows is open. With the
setting off, nothing is downloaded until the user presses Install.
