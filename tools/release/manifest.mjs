#!/usr/bin/env node
// Builds the update manifest (latest.json) and the checksum list for a release, and signs the
// manifest when an update-signing key is supplied.
//
// Invariants: Node 22 or later, no dependencies. The manifest is a pure function of the files in
// the dist directory, the version, the notes and the publication time it is given, so a rebuild
// of the same inputs is byte-identical. `platforms` follows the static format the desktop app's
// updater reads (an address and the updater signature per platform) and lists a platform only
// when both its update bundle and that bundle's .sig file are present; `cli` lists the command
// line packages. With --tauri-conf, every listed bundle must carry an updater signature that
// the public key in that file accepts, made for this version; otherwise nothing is written,
// because installed desktop apps would refuse the bundle. The signing key is read from the
// environment variable named by --sign-key-env, is never written anywhere and never printed.
// The format is described in docs/RELEASING.md; installed copies read it, so changing a field
// is a compatibility break.
//
// Usage: node tools/release/manifest.mjs --dist dist --version 0.1.1 --repo owner/name
//          --pub-date 2026-12-15T20:00:00Z [--notes-file notes.md] [--os-signed darwin-aarch64,...]
//          [--sign-key-env UPDATE_SIGNING_KEY] [--tauri-conf crates/app/tauri.conf.json]

import { createHash, createPrivateKey, createPublicKey, sign, verify } from "node:crypto";
import { realpathSync } from "node:fs";
import { readFile, readdir, stat, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

/**
 * The platforms a release may carry, and the archive type of the command line package. These
 * are the keys the command line program asks for (`platform_key` in
 * crates/runtime/src/update.rs); a key missing here is a computer that never sees an update.
 */
export const PLATFORMS = {
  "darwin-aarch64": "tar.gz",
  "darwin-x86_64": "tar.gz",
  "windows-x86_64": "zip",
  "windows-aarch64": "zip",
};

/** The platforms the desktop app's update bundle is built for. */
export const APP_PLATFORMS = ["darwin-aarch64", "darwin-x86_64", "windows-x86_64", "windows-aarch64"];

const MAX_NOTES = 4000;

/** The file name of the command line package for one platform. */
export function packageName(version, platform) {
  const format = PLATFORMS[platform];
  if (!format) throw new Error(`unknown platform ${platform}`);
  return `opendive-${version}-${platform}.${format}`;
}

/** The file name of the desktop app's update bundle for one platform. */
export function appBundleName(version, platform) {
  if (!APP_PLATFORMS.includes(platform)) throw new Error(`unknown platform ${platform}`);
  return platform.startsWith("darwin-") ? `OpenDive-${version}-${platform}.app.tar.gz` : `OpenDive-${version}-${platform}-setup.exe`;
}

/**
 * Builds the manifest object.
 *
 * `files` is a list of { name, sha256, size } for the files of the release. `signatures` maps a
 * bundle's file name to the text of its updater signature (.sig) file. `osSigned` lists the
 * platforms whose command line program carries an OS code signature. Platforms without a file
 * are left out; a release without any command line package is refused.
 */
export function buildManifest({ version, repo, notes = "", pubDate, files, signatures = {}, osSigned = [] }) {
  if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(version)) throw new Error(`bad version ${version}`);
  if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repo)) throw new Error(`bad repository ${repo}`);
  if (Number.isNaN(Date.parse(pubDate))) throw new Error(`bad publication time ${pubDate}`);
  const tag = `v${version}`;
  const address = (name) => `https://github.com/${repo}/releases/download/${tag}/${name}`;
  const find = (name) => {
    const file = files.find((f) => f.name === name);
    if (file && !/^[0-9a-f]{64}$/.test(file.sha256)) throw new Error(`bad checksum for ${name}`);
    return file;
  };
  const platforms = {};
  const cli = {};
  for (const platform of APP_PLATFORMS) {
    const bundleName = appBundleName(version, platform);
    const bundle = find(bundleName);
    const signature = String(signatures[bundleName] ?? "").trim();
    if (bundle && signature.length > 0) {
      platforms[platform] = { url: address(bundleName), signature, sha256: bundle.sha256, size: bundle.size };
    }
  }
  for (const platform of Object.keys(PLATFORMS)) {
    const name = packageName(version, platform);
    const file = find(name);
    if (file) {
      cli[platform] = { url: address(name), sha256: file.sha256, size: file.size, format: PLATFORMS[platform], os_signed: osSigned.includes(platform) };
    }
  }
  if (Object.keys(cli).length === 0) throw new Error("no command line package was found for any platform");
  const text = String(notes).replace(/\r\n?/g, "\n").trim();
  return {
    schema: 1,
    version,
    tag,
    pub_date: new Date(pubDate).toISOString().replace(/\.\d{3}Z$/, "Z"),
    notes: text.length > MAX_NOTES ? `${text.slice(0, MAX_NOTES - 3)}...` : text,
    notes_url: `https://github.com/${repo}/releases/tag/${tag}`,
    platforms,
    cli,
  };
}

/** The exact bytes of latest.json for a manifest object. */
export function serializeManifest(manifest) {
  return `${JSON.stringify(manifest, null, 2)}\n`;
}

/** The checksum list in the format `sha256sum -c` and `shasum -a 256 -c` read. */
export function checksumList(files) {
  return files
    .slice()
    .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))
    .map((f) => `${f.sha256}  ${f.name}\n`)
    .join("");
}

/** Signs the manifest bytes with an Ed25519 private key in PEM form; returns base64. */
export function signManifest(bytes, privateKeyPem) {
  const key = createPrivateKey(privateKeyPem);
  if (key.asymmetricKeyType !== "ed25519") throw new Error("the update-signing key must be an Ed25519 key");
  return sign(null, Buffer.from(bytes), key).toString("base64");
}

/** Checks a base64 signature made by signManifest against an Ed25519 public key in PEM form. */
export function verifyManifest(bytes, signatureBase64, publicKeyPem) {
  try {
    return verify(null, Buffer.from(bytes), createPublicKey(publicKeyPem), Buffer.from(signatureBase64, "base64"));
  } catch {
    return false;
  }
}

const ED25519_SPKI_PREFIX = Buffer.from("302a300506032b6570032100", "hex");

/**
 * What is wrong with a desktop app bundle's updater signature, or null when the installed app
 * would accept it.
 *
 * `signature` is the text of the bundle's .sig file and `publicKey` the `plugins.updater.pubkey`
 * of the app's configuration: both are base64 of minisign text, as the bundler writes them. The
 * check is the one the app's updater makes: the signature must come from that key and match the
 * file, and the version written into it must be `version`. Older bundlers wrote no version;
 * that passes unless `requireVersion` is set, as it must be when the app's configuration sets
 * `plugins.updater.requireSignedVersion`.
 */
export function updaterSignatureProblem({ bytes, signature, publicKey, version, requireVersion = false }) {
  const decode = (text) => Buffer.from(String(text).trim(), "base64").toString("utf8").split("\n").map((line) => line.replace(/\r$/, ""));
  const keyLine = decode(publicKey).find((line) => line.length > 0 && !line.startsWith("untrusted comment:")) ?? "";
  const key = Buffer.from(keyLine, "base64");
  if (key.length !== 42 || key.subarray(0, 2).toString("latin1") !== "Ed") return "the updater public key is not a minisign public key";
  const lines = decode(signature);
  if (lines.length < 4 || !lines[0].startsWith("untrusted comment:") || !lines[2].startsWith("trusted comment: ")) return "the signature is not the contents of a .sig file";
  const signed = Buffer.from(lines[1], "base64");
  const globalSignature = Buffer.from(lines[3], "base64");
  const algorithm = signed.subarray(0, 2).toString("latin1");
  if (signed.length !== 74 || globalSignature.length !== 64 || (algorithm !== "ED" && algorithm !== "Ed")) return "the signature is not the contents of a .sig file";
  if (!signed.subarray(2, 10).equals(key.subarray(2, 10))) return "it was signed with another key than the one the app trusts (plugins.updater.pubkey)";
  const ed25519 = createPublicKey({ key: Buffer.concat([ED25519_SPKI_PREFIX, key.subarray(10)]), format: "der", type: "spki" });
  // "ED" signs the BLAKE2b-512 hash of the file, the older "Ed" the file itself.
  const message = algorithm === "ED" ? createHash("blake2b512").update(bytes).digest() : Buffer.from(bytes);
  if (!verify(null, message, ed25519, signed.subarray(10))) return "the signature does not match the file";
  const trusted = lines[2].slice("trusted comment: ".length);
  if (!verify(null, Buffer.concat([signed.subarray(10), Buffer.from(trusted, "utf8")]), ed25519, globalSignature)) return "the signature's trusted comment was changed after signing";
  const signedVersion = trusted.split("\t").find((field) => field.startsWith("version:"))?.slice("version:".length);
  if (signedVersion === undefined) return requireVersion ? "its signature carries no version, and the app requires one (plugins.updater.requireSignedVersion)" : null;
  if (signedVersion.replace(/^v/, "") !== version) return `it was signed as version ${signedVersion}, not ${version}`;
  return null;
}

function option(argv, name, fallback) {
  const at = argv.indexOf(name);
  if (at < 0) return fallback;
  if (argv[at + 1] === undefined) throw new Error(`${name} needs a value`);
  return argv[at + 1];
}

async function main(argv) {
  const dist = resolve(option(argv, "--dist", "dist"));
  const version = option(argv, "--version");
  const repo = option(argv, "--repo");
  const pubDate = option(argv, "--pub-date");
  if (!version || !repo || !pubDate) throw new Error("--version, --repo and --pub-date are required");
  const notesFile = option(argv, "--notes-file");
  const notes = notesFile ? await readFile(resolve(notesFile), "utf8") : "";
  const osSigned = String(option(argv, "--os-signed", "")).split(",").map((s) => s.trim()).filter(Boolean);

  // Every file of the release is hashed, so the checksum list and the attestation cover all of
  // them. Files of another version, and this tool's own outputs, are left out.
  const generated = new Set(["latest.json", "latest.json.sig", "SHA256SUMS"]);
  const belongs = (name) => name.startsWith(`opendive-${version}-`) || name.startsWith(`OpenDive-${version}-`);
  const files = [];
  const signatures = {};
  const contents = new Map();
  for (const name of (await readdir(dist)).sort()) {
    if (generated.has(name) || !belongs(name)) continue;
    const path = join(dist, name);
    const bytes = await readFile(path);
    files.push({ name, sha256: createHash("sha256").update(bytes).digest("hex"), size: (await stat(path)).size });
    if (name.endsWith(".sig")) signatures[name.slice(0, -4)] = bytes.toString("utf8");
    else contents.set(name, bytes);
  }

  const manifest = buildManifest({ version, repo, notes, pubDate, files, signatures, osSigned });

  // The app from this same commit trusts one public key. A bundle that key does not accept
  // would be published, offered to every installed app and refused by each of them, and nothing
  // else in a release run would say so.
  const tauriConf = option(argv, "--tauri-conf");
  if (tauriConf && Object.keys(manifest.platforms).length > 0) {
    const updater = JSON.parse(await readFile(resolve(tauriConf), "utf8"))?.plugins?.updater;
    const publicKey = updater?.pubkey;
    if (typeof publicKey !== "string" || publicKey.length === 0) throw new Error(`${tauriConf} has no plugins.updater.pubkey`);
    const requireVersion = updater.requireSignedVersion === true;
    const problems = [];
    for (const [platform, entry] of Object.entries(manifest.platforms)) {
      const name = appBundleName(version, platform);
      const problem = updaterSignatureProblem({ bytes: contents.get(name), signature: entry.signature, publicKey, version, requireVersion });
      if (problem) problems.push(`${name}: ${problem}`);
    }
    if (problems.length > 0) throw new Error(`installed desktop apps would refuse this release's update bundles, so nothing was written\n  ${problems.join("\n  ")}`);
    process.stdout.write("manifest: every desktop app bundle is signed with the key the app trusts\n");
  }

  const bytes = serializeManifest(manifest);
  await writeFile(join(dist, "latest.json"), bytes);
  const hashed = (text) => ({ sha256: createHash("sha256").update(text).digest("hex"), size: Buffer.byteLength(text) });
  const listed = [...files, { name: "latest.json", ...hashed(bytes) }];

  const keyEnv = option(argv, "--sign-key-env");
  const pem = keyEnv ? process.env[keyEnv] : undefined;
  if (pem && pem.trim().length > 0) {
    const signature = `${signManifest(bytes, pem)}\n`;
    await writeFile(join(dist, "latest.json.sig"), signature);
    listed.push({ name: "latest.json.sig", ...hashed(signature) });
    process.stdout.write("manifest: latest.json signed\n");
  } else {
    process.stdout.write("manifest: latest.json NOT signed (no update-signing key)\n");
  }
  await writeFile(join(dist, "SHA256SUMS"), checksumList(listed));
  process.stdout.write(`manifest: command line packages for ${Object.keys(manifest.cli).join(", ")}\n`);
  process.stdout.write(`manifest: desktop app bundles for ${Object.keys(manifest.platforms).join(", ") || "no platform"}\n`);
}

// True when this file is the program node was started with. The path is resolved through
// symbolic links first, as node does for the file it runs; without that, starting the tool
// through a linked folder would do nothing and still exit with 0.
function startedDirectly() {
  try {
    return import.meta.url === pathToFileURL(realpathSync(resolve(process.argv[1]))).href;
  } catch {
    return false;
  }
}

if (startedDirectly()) {
  main(process.argv.slice(2)).catch((error) => {
    process.stderr.write(`manifest: ${error && error.message ? error.message : error}\n`);
    process.exitCode = 2;
  });
}
