# Release test files

`v0.2.0/` is a whole release as the Release workflow publishes it, with stand-ins for the
programs. Nothing in it runs: the "programs", installers and disk images are a few lines of text.

What is real is everything an installed copy depends on:

- the file names (`opendive-<version>-<platform>.tar.gz` and `.zip`,
  `OpenDive-<version>-<platform>.app.tar.gz`, `.dmg` and `-setup.exe`, and the `.sig` files);
- the layout inside each command line package: `opendive` and `LICENSE` at the root of a
  `.tar.gz`, `opendive.exe` and `LICENSE.txt` at the root of a `.zip`;
- the updater signatures: each `.sig` is a signature of its bundle in the form the app bundler
  writes, with the version in it. They were made with a key that was thrown away at once; its
  public half is in `tauri.conf.json` beside this file, where the release tools look for it;
- `latest.json` and `SHA256SUMS`, written by `tools/release/manifest.mjs` from the other files.

`signer/` holds one small file signed by the bundler's own signer (`cargo tauri signer sign`,
again with a key that no longer exists) and that key's public half. It shows that the signature
check in `manifest.mjs` accepts what the real signer writes.

Three tests read these files, so the release tools and the two programs that update themselves
from a release cannot drift apart unnoticed:

| Test | What it proves |
|---|---|
| `tools/release/test/release.test.mjs` | running `manifest.mjs` on these files the way the workflow does gives exactly this `latest.json` and `SHA256SUMS`; the names and layouts are the ones `release.yml` makes; a bundle signed with the wrong key or for another version stops the release; `crates/app/release/latest.example.json` is this `latest.json` |
| `crates/runtime/src/update.rs` (`cargo test -p opendive-runtime`) | the command line program's update code finds a build for every platform it can run on, accepts each address, size and checksum, and finds the program inside each package |
| `crates/app/src/update.rs` (`cargo test -p opendive-app`) | the desktop app's updater reads the same manifest and finds a well-formed bundle for all four platforms |

## Making them again

Do this when `release.yml` changes a file name or the layout of a package.

1. Make the packages with the workflow's own commands:
   `tar -czf <name>.tar.gz -C <folder> opendive LICENSE` on macOS, and a zip with `opendive.exe`
   and `LICENSE.txt` at its root for Windows (the workflow uses PowerShell's `Compress-Archive`;
   `zip -j` makes the same layout). Pass `--uid 501 --gid 20 --uname runner --gname staff` to
   `tar` so no local account name ends up in an archive.
2. Sign the bundles and write the manifest, the checksums and the app's example manifest:

   ```text
   node tools/release/remake-fixtures.mjs
   ```

3. Run the three tests.
