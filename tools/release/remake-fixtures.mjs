#!/usr/bin/env node
// Signs the stand-in desktop app bundles in test/fixtures/v0.2.0/ again and rewrites everything
// that follows from them: test/fixtures/tauri.conf.json (the public key), latest.json and
// SHA256SUMS in that folder, and crates/app/release/latest.example.json. It is not part of a
// release; it only keeps the test files in step (test/fixtures/README.md).
//
// Invariants: Node 22 or later, no dependencies. The key pair is made here, used once and never
// written anywhere; only its public half is kept. The signatures have the form the app bundler
// writes (base64 of a minisign signature of the file's BLAKE2b-512 hash, with the file name and
// the version in the trusted comment), so the release tools and the app's own checks read them
// as they read real ones. Run it after changing a file in test/fixtures/v0.2.0/, then run the
// tests. It lives outside the test folder so that a plain `node --test` never runs it.
//
// Usage: node tools/release/remake-fixtures.mjs

import { execFileSync } from "node:child_process";
import { createHash, generateKeyPairSync, randomBytes, sign } from "node:crypto";
import { copyFileSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { APP_PLATFORMS, appBundleName } from "./manifest.mjs";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const HERE = join(ROOT, "tools", "release", "test", "fixtures");
const VERSION = "0.2.0";
const RELEASE = join(HERE, `v${VERSION}`);

const { publicKey, privateKey } = generateKeyPairSync("ed25519");
const keyId = randomBytes(8);
const rawPublicKey = publicKey.export({ format: "der", type: "spki" }).subarray(-32);
const publicKeyText = `untrusted comment: minisign public key: ${Buffer.from(keyId).reverse().toString("hex").toUpperCase()}\n${Buffer.concat([Buffer.from("Ed"), keyId, rawPublicKey]).toString("base64")}\n`;
writeFileSync(join(HERE, "tauri.conf.json"), `${JSON.stringify({ plugins: { updater: { pubkey: Buffer.from(publicKeyText).toString("base64") } } }, null, 2)}\n`);

// The names the bundler gives the files it signs, before the release workflow renames them.
const builtName = { "darwin-aarch64": "OpenDive.app.tar.gz", "darwin-x86_64": "OpenDive.app.tar.gz", "windows-x86_64": `OpenDive_${VERSION}_x64-setup.exe`, "windows-aarch64": `OpenDive_${VERSION}_arm64-setup.exe` };
for (const platform of APP_PLATFORMS) {
  const bundle = join(RELEASE, appBundleName(VERSION, platform));
  const signature = sign(null, createHash("blake2b512").update(readFileSync(bundle)).digest(), privateKey);
  const trusted = `timestamp:1800000000\tfile:${builtName[platform]}\tversion:${VERSION}`;
  const globalSignature = sign(null, Buffer.concat([signature, Buffer.from(trusted)]), privateKey);
  const text = `untrusted comment: signature from tauri secret key\n${Buffer.concat([Buffer.from("ED"), keyId, signature]).toString("base64")}\ntrusted comment: ${trusted}\n${globalSignature.toString("base64")}\n`;
  writeFileSync(`${bundle}.sig`, Buffer.from(text).toString("base64"));
}

// The arguments of the "Write latest.json and SHA256SUMS" step of the Release workflow, for a
// release with no code-signing certificate and no update-signing key.
execFileSync(process.execPath, [join(ROOT, "tools", "release", "manifest.mjs"), "--dist", RELEASE, "--version", VERSION, "--repo", "genclass-dev/OpenDive", "--pub-date", "2027-01-15T12:00:00Z", "--notes-file", join(RELEASE, "notes.md"), "--os-signed", "", "--sign-key-env", "UPDATE_SIGNING_KEY", "--tauri-conf", join(HERE, "tauri.conf.json")], { stdio: "inherit", env: { PATH: process.env.PATH } });
copyFileSync(join(RELEASE, "latest.json"), join(ROOT, "crates", "app", "release", "latest.example.json"));
