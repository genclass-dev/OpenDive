#!/usr/bin/env node
// Version arithmetic for releases: which version comes next, and how to write it into the
// workspace manifest and lockfile.
//
// Invariants: Node 22 or later, no dependencies. Only the `version` key of the
// `[workspace.package]` table is ever rewritten, and only lockfile packages without a `source`
// (the workspace's own crates) that carried the old version. A tag is a release tag only if it
// is exactly vMAJOR.MINOR.PATCH with an optional -prerelease part.
//
// Usage:
//   node tools/release/version.mjs current [--cargo Cargo.toml]
//   node tools/release/version.mjs next --tags-file tags.txt [--cargo Cargo.toml]
//   node tools/release/version.mjs set 0.1.1 [--cargo Cargo.toml] [--lock Cargo.lock]
//   node tools/release/version.mjs check v0.1.1 [--cargo Cargo.toml]

import { realpathSync } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const VERSION = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z]+(?:[.-][0-9A-Za-z]+)*))?$/;

/** Parses MAJOR.MINOR.PATCH[-pre] (no leading "v"). Returns null when it is anything else. */
export function parseVersion(text) {
  const m = String(text).trim().match(VERSION);
  if (!m) return null;
  return { major: Number(m[1]), minor: Number(m[2]), patch: Number(m[3]), pre: m[4] ?? null };
}

/** Orders two parsed versions; a prerelease sorts before the release it leads to. */
export function compareVersions(a, b) {
  for (const key of ["major", "minor", "patch"]) if (a[key] !== b[key]) return a[key] < b[key] ? -1 : 1;
  if (a.pre === b.pre) return 0;
  if (a.pre === null) return 1;
  if (b.pre === null) return -1;
  return a.pre < b.pre ? -1 : 1;
}

/** The version a release tag names ("v1.2.3" gives "1.2.3"), or null for any other tag. */
export function versionOfTag(tag) {
  const text = String(tag).trim();
  if (!text.startsWith("v")) return null;
  return parseVersion(text.slice(1)) ? text.slice(1) : null;
}

/**
 * The version the next automatic release gets.
 *
 * With no stable release tag yet it is the manifest's version; when the manifest is already
 * ahead of the newest stable tag it is the manifest's version; otherwise the newest stable tag
 * with its patch number raised by one. Prerelease tags are ignored.
 */
export function nextVersion({ tags, cargoVersion }) {
  const manifest = parseVersion(cargoVersion);
  if (!manifest) throw new Error(`the manifest version "${cargoVersion}" is not MAJOR.MINOR.PATCH`);
  const base = { major: manifest.major, minor: manifest.minor, patch: manifest.patch, pre: null };
  const stable = tags
    .map(versionOfTag)
    .filter(Boolean)
    .map(parseVersion)
    .filter((v) => v.pre === null)
    .sort(compareVersions);
  const show = (v) => `${v.major}.${v.minor}.${v.patch}`;
  if (stable.length === 0) return show(base);
  const newest = stable[stable.length - 1];
  if (compareVersions(base, newest) > 0) return show(base);
  return show({ ...newest, patch: newest.patch + 1 });
}

function workspacePackageSpan(toml) {
  const lines = toml.split("\n");
  let start = -1;
  let end = lines.length;
  for (let i = 0; i < lines.length; i += 1) {
    const header = lines[i].match(/^\s*\[([^\]]+)\]\s*(?:#.*)?$/);
    if (!header) continue;
    if (start >= 0) {
      end = i;
      break;
    }
    if (header[1].trim() === "workspace.package") start = i;
  }
  return { lines, start, end };
}

/** Reads `version` from the `[workspace.package]` table of a root Cargo.toml. */
export function readWorkspaceVersion(toml) {
  const { lines, start, end } = workspacePackageSpan(toml);
  if (start < 0) throw new Error("Cargo.toml has no [workspace.package] table");
  for (let i = start + 1; i < end; i += 1) {
    const m = lines[i].match(/^\s*version\s*=\s*"([^"]*)"/);
    if (m) return m[1];
  }
  throw new Error("[workspace.package] has no version");
}

/** Returns the manifest text with the workspace version replaced; nothing else changes. */
export function setWorkspaceVersion(toml, version) {
  if (!parseVersion(version)) throw new Error(`"${version}" is not MAJOR.MINOR.PATCH`);
  const { lines, start, end } = workspacePackageSpan(toml);
  if (start < 0) throw new Error("Cargo.toml has no [workspace.package] table");
  for (let i = start + 1; i < end; i += 1) {
    if (/^\s*version\s*=\s*"[^"]*"/.test(lines[i])) {
      lines[i] = lines[i].replace(/^(\s*version\s*=\s*")[^"]*(")/, `$1${version}$2`);
      return lines.join("\n");
    }
  }
  throw new Error("[workspace.package] has no version");
}

/**
 * Returns the lockfile text with the workspace's own crates moved from `from` to `to`.
 * Only `[[package]]` blocks without a `source` line and with version `from` are touched.
 */
export function setLockVersions(lock, from, to) {
  if (!parseVersion(to)) throw new Error(`"${to}" is not MAJOR.MINOR.PATCH`);
  const blocks = lock.split(/(?=^\[\[package\]\]\s*$)/m);
  return blocks
    .map((block) => {
      if (!block.startsWith("[[package]]")) return block;
      if (/^source\s*=/m.test(block)) return block;
      const m = block.match(/^version\s*=\s*"([^"]*)"/m);
      if (!m || m[1] !== from) return block;
      return block.replace(/^(version\s*=\s*")[^"]*(")/m, `$1${to}$2`);
    })
    .join("");
}

function option(argv, name, fallback) {
  const at = argv.indexOf(name);
  if (at < 0) return fallback;
  if (argv[at + 1] === undefined) throw new Error(`${name} needs a value`);
  return argv[at + 1];
}

async function main(argv) {
  const command = argv[0];
  const cargoPath = resolve(option(argv, "--cargo", "Cargo.toml"));
  const toml = await readFile(cargoPath, "utf8");
  const current = readWorkspaceVersion(toml);
  if (command === "current") {
    process.stdout.write(`${current}\n`);
    return;
  }
  if (command === "next") {
    const tagsFile = option(argv, "--tags-file");
    if (!tagsFile) throw new Error("next needs --tags-file");
    const tags = (await readFile(resolve(tagsFile), "utf8")).split("\n").map((t) => t.trim()).filter(Boolean);
    process.stdout.write(`${nextVersion({ tags, cargoVersion: current })}\n`);
    return;
  }
  if (command === "set") {
    const version = argv[1];
    if (!version || !parseVersion(version)) throw new Error("set needs a version like 0.1.1");
    await writeFile(cargoPath, setWorkspaceVersion(toml, version));
    const lockPath = resolve(option(argv, "--lock", "Cargo.lock"));
    let lock = null;
    try {
      lock = await readFile(lockPath, "utf8");
    } catch (error) {
      if (!error || error.code !== "ENOENT") throw error;
    }
    if (lock !== null) await writeFile(lockPath, setLockVersions(lock, current, version));
    process.stdout.write(`${current} -> ${version}\n`);
    return;
  }
  if (command === "check") {
    const wanted = versionOfTag(argv[1] ?? "");
    if (!wanted) throw new Error("check needs a tag like v0.1.1");
    if (wanted !== current) throw new Error(`the tag says ${wanted} but Cargo.toml says ${current}`);
    process.stdout.write(`${current}\n`);
    return;
  }
  throw new Error("usage: version.mjs current | next --tags-file f | set <version> | check <tag>");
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
    process.stderr.write(`version: ${error && error.message ? error.message : error}\n`);
    process.exitCode = 2;
  });
}
