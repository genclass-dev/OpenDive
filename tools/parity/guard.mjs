#!/usr/bin/env node
// Judges the change a coding agent left in the working tree before the parity workflow turns it
// into a pull request, and writes the pull request text.
//
// Invariants: Node 22 or later, no dependencies. The verdict is a pure function of the staged
// change and the run's records (the command line part only gathers them with read-only git
// commands). A change with an `error` never becomes a pull request. A change with a `review`
// reason becomes a pull request that is never set to merge by itself. Nothing the agent or an
// upstream page wrote is used as a command; their text reaches the pull request only through
// safeLine.
//
// Usage: node tools/parity/guard.mjs --records-dir dir --issues issues.json --out-dir dir
//          [--run-url url]      (run inside the repository, with the change staged)

import { execFile } from "node:child_process";
import { realpathSync } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";

import { readRecords } from "./issues.mjs";
import { RECORD_ID } from "./lib/records.mjs";
import { safeLine, safeUrl } from "./lib/safe.mjs";

/** The statuses a ledger file may carry. */
export const STATUSES = ["implemented", "already-covered", "not-applicable", "blocked"];

const LEDGER_DIR = "tools/parity/ledger/";
const MAX_ADDED_LINES = 1500;
const COPY_WINDOW = 60;

/** Why a path may not merge without a person reading it, or null when it is ordinary code. */
export function protectedReason(path) {
  const name = path.slice(path.lastIndexOf("/") + 1);
  if (path.startsWith(".github/")) return "changes workflows or repository settings";
  if (path.startsWith(LEDGER_DIR)) return null;
  if (path.startsWith("tools/")) return "changes the release or parity tooling";
  if (path.startsWith(".cargo/") || name === "rust-toolchain" || name === "rust-toolchain.toml") return "changes the build configuration";
  if (path === "LICENSE" || path === ".gitignore" || path === "docs/PARITY.md" || path === "docs/RELEASING.md") return "changes a protected project file";
  if (name === "build.rs") return "changes a build script";
  if (name === "Info.plist" || name === "Entitlements.plist" || name.endsWith(".entitlements") || name.endsWith(".manifest")) return "changes app permissions or identity";
  if (name === "tauri.conf.json" || /(^|\/)capabilities\//.test(path)) return "changes app permissions or identity";
  if (name === "update.rs") return "changes how the app updates itself";
  if (name === "safety.rs" || /(^|\/)safety\//.test(path)) return "changes the safety checks";
  return null;
}

function lockPackages(lock) {
  const found = new Set();
  for (const block of String(lock ?? "").split(/^\[\[package\]\]\s*$/m).slice(1)) {
    const name = block.match(/^name\s*=\s*"([^"]+)"/m);
    const source = block.match(/^source\s*=\s*"([^"]+)"/m);
    if (name && source) found.add(`${name[1]} (${source[1].startsWith("registry+") ? "registry" : "other source"})`);
  }
  return found;
}

/** Third-party packages that are in the new lockfile but not in the old one. */
export function newLockPackages(before, after) {
  const old = lockPackages(before);
  return [...lockPackages(after)].filter((p) => !old.has(p)).sort();
}

function addedAndRemoved(diffText) {
  const added = [];
  const removed = [];
  let file = "";
  for (const line of String(diffText).split("\n")) {
    if (line.startsWith("+++ ")) {
      file = line.slice(4).replace(/^b\//, "");
      continue;
    }
    if (line.startsWith("--- ")) continue;
    if (line.startsWith("+")) added.push({ file, text: line.slice(1) });
    else if (line.startsWith("-")) removed.push({ file, text: line.slice(1) });
  }
  return { added, removed };
}

function flat(text) {
  return String(text).toLowerCase().replace(/[^a-z0-9]+/g, " ").trim();
}

/** True when a run of the excerpt at least COPY_WINDOW characters long appears in the added text. */
export function copiesExcerpt(addedText, excerpt) {
  const hay = flat(addedText);
  const needle = flat(String(excerpt).replace(/^\.\.\.|\.\.\.$/g, ""));
  if (needle.length < COPY_WINDOW) return needle.length >= 30 && hay.includes(needle);
  for (let i = 0; i + COPY_WINDOW <= needle.length; i += 10) {
    if (hay.includes(needle.slice(i, i + COPY_WINDOW))) return true;
  }
  return hay.includes(needle.slice(needle.length - COPY_WINDOW));
}

/**
 * Judges a change.
 *
 * `files` is [{ status, path, binary, mode }], `ledgers` maps a record id to the text of its
 * ledger file (or null when the file is missing), `records` are the run's records.
 * Returns { errors, review, statuses, notes, release }.
 */
export function evaluate({ files, records, ledgers, diffText = "", lockBefore = "", lockAfter = "" }) {
  const errors = [];
  const review = [];
  const statuses = {};
  const notes = {};
  const ids = records.map((r) => r.id);

  if (files.length === 0) errors.push("the agent left no change at all (not even a ledger file)");
  for (const file of files) {
    if (file.path.startsWith("/") || file.path.split("/").includes("..") || file.path === ".git" || file.path.startsWith(".git/")) {
      errors.push(`unsafe path ${safeLine(file.path, 120)}`);
    }
    if (file.mode === "120000") errors.push(`${safeLine(file.path, 120)} is a symbolic link`);
    if (file.mode === "160000") errors.push(`${safeLine(file.path, 120)} is a submodule`);
    // The automation never proposes a change to the workflows or tools that run and judge it.
    if (file.path.startsWith(".github/") || (file.path.startsWith("tools/") && !file.path.startsWith(LEDGER_DIR))) {
      errors.push(`${safeLine(file.path, 120)} is part of the automation itself, which the agent may not change`);
    }
  }

  for (const id of ids) {
    const text = ledgers[id];
    if (text === null || text === undefined) {
      errors.push(`no ledger file for ${id}`);
      continue;
    }
    let ledger;
    try {
      ledger = JSON.parse(text);
    } catch {
      errors.push(`the ledger file for ${id} is not valid JSON`);
      continue;
    }
    if (!ledger || typeof ledger !== "object" || ledger.id !== id) errors.push(`the ledger file for ${id} names another record`);
    else if (!STATUSES.includes(ledger.status)) errors.push(`the ledger file for ${id} has an unknown status`);
    else if (typeof ledger.notes !== "string" || ledger.notes.trim().length === 0 || ledger.notes.length > 1500) errors.push(`the ledger file for ${id} needs notes of 1 to 1500 characters`);
    else if (ledger.tests !== undefined && !(Array.isArray(ledger.tests) && ledger.tests.every((t) => typeof t === "string"))) errors.push(`the ledger file for ${id} has a bad tests list`);
    else {
      statuses[id] = ledger.status;
      notes[id] = ledger.notes;
    }
  }
  for (const file of files) {
    if (!file.path.startsWith(LEDGER_DIR)) continue;
    const id = file.path.slice(LEDGER_DIR.length).replace(/\.json$/, "");
    if (file.path.endsWith("/.gitkeep")) continue;
    if (!file.path.endsWith(".json") || !RECORD_ID.test(id) || !ids.includes(id)) errors.push(`${safeLine(file.path, 120)} is not the ledger file of a record in this run`);
    else if (file.status !== "A") review.push(`rewrites the existing ledger file of ${id}`);
  }

  const product = files.filter((f) => !f.path.startsWith(LEDGER_DIR));
  const implemented = ids.filter((id) => statuses[id] === "implemented");
  if (implemented.length > 0 && product.length === 0) errors.push("a record is marked implemented but nothing outside the ledger changed");
  if (implemented.length === 0 && product.length > 0 && errors.length === 0) review.push("files changed although no record is marked implemented");

  const reasons = new Map();
  for (const file of product) {
    const reason = protectedReason(file.path);
    if (reason) reasons.set(reason, [...(reasons.get(reason) ?? []), file.path]);
    if (file.binary) reasons.set("adds or changes a binary file", [...(reasons.get("adds or changes a binary file") ?? []), file.path]);
  }
  for (const [reason, paths] of reasons) review.push(`${reason}: ${paths.slice(0, 5).map((p) => safeLine(p, 100)).join(", ")}${paths.length > 5 ? ` and ${paths.length - 5} more` : ""}`);

  const packages = newLockPackages(lockBefore, lockAfter);
  if (packages.length > 0) review.push(`adds third-party packages: ${packages.slice(0, 8).map((p) => safeLine(p, 80)).join(", ")}${packages.length > 8 ? ` and ${packages.length - 8} more` : ""}`);

  const { added, removed } = addedAndRemoved(diffText);
  const isTest = (line) => /#\[(?:[a-z_:]+::)?test\b/.test(line.text);
  const testsAdded = added.filter(isTest).length;
  const testsRemoved = removed.filter(isTest).length;
  if (testsRemoved > testsAdded) review.push(`removes more tests than it adds (${testsRemoved} removed, ${testsAdded} added)`);
  if (added.length > MAX_ADDED_LINES) review.push(`is large (${added.length} added lines)`);
  const addedText = added.filter((line) => !line.file.startsWith(LEDGER_DIR)).map((line) => line.text).join("\n");
  for (const record of records) {
    if (copiesExcerpt(addedText, record.excerpt ?? "")) review.push(`appears to copy text from the upstream source of ${record.id}`);
  }

  return { errors, review, statuses, notes, release: implemented.length > 0 && errors.length === 0 };
}

/** The title, body and commit message of the pull request for a judged change. */
export function renderPullRequest({ records, issues = {}, verdict, runUrl = "", autoMergeWanted = true }) {
  const count = records.length;
  const title = `Skydive parity: ${count} upstream change${count === 1 ? "" : "s"}`;
  const rows = [];
  const commitLines = [];
  for (const record of records) {
    const status = verdict.statuses[record.id] ?? "unknown";
    const issue = issues[record.id];
    const link = Number.isInteger(issue) ? `${status === "blocked" ? "Refs" : "Closes"} #${issue}` : "no issue";
    rows.push(`| \`${record.id}\` | ${status} | ${link} | ${safeLine(verdict.notes[record.id] ?? "", 500)} |`);
    commitLines.push(`- ${record.id}: ${status}${Number.isInteger(issue) ? ` (#${issue})` : ""}`);
  }
  const url = safeUrl(runUrl);
  const body = [
    `The parity workflow prepared this pull request for ${count} upstream change${count === 1 ? "" : "s"} found by the watcher.`,
    "",
    "| record | status | issue | notes |",
    "|---|---|---|---|",
    ...rows,
    "",
    `Before this pull request was opened, the workflow ran the formatter check, clippy with warnings as errors, the tests on Linux, macOS and Windows, and the type-checks for both Windows targets on this exact change${url ? ` ([run](${url}))` : ""}.`,
    "",
    verdict.review.length > 0
      ? ["**Held for a person.** This pull request will not merge by itself because it:", "", ...verdict.review.map((r) => `- ${r}`)].join("\n")
      : autoMergeWanted
        ? "Nothing in this change touches protected files, dependencies or binary files, so it is set to merge once the required checks pass."
        : "Automatic merging is switched off for this repository (PARITY_AUTO_MERGE is false), so a person merges this.",
    "",
    "OpenDive matches behaviour described in public notes. Nothing here may copy OpenAI code, text or assets; read the change with that in mind.",
    "",
  ].join("\n");
  const commitMessage = [title, "", "Records:", ...commitLines, ""].join("\n");
  return { title, body, commitMessage };
}

function option(argv, name, fallback) {
  const at = argv.indexOf(name);
  if (at < 0) return fallback;
  if (argv[at + 1] === undefined) throw new Error(`${name} needs a value`);
  return argv[at + 1];
}

async function gather() {
  const run = promisify(execFile);
  const git = async (args, allowFail = false) => {
    try {
      return (await run("git", args, { maxBuffer: 256 * 1024 * 1024 })).stdout;
    } catch (error) {
      if (allowFail) return "";
      throw error;
    }
  };
  const raw = (await git(["diff", "--cached", "--raw", "-z", "--no-renames", "--abbrev=40"])).split("\0");
  const files = [];
  for (let i = 0; i + 1 < raw.length; i += 2) {
    const meta = raw[i].split(" ");
    files.push({ status: meta[4], mode: meta[1], path: raw[i + 1], binary: false });
  }
  const numstat = (await git(["diff", "--cached", "--numstat", "-z", "--no-renames"])).split("\0").filter(Boolean);
  for (const line of numstat) {
    const [added, deleted, ...rest] = line.split("\t");
    const file = files.find((f) => f.path === rest.join("\t"));
    if (file && added === "-" && deleted === "-") file.binary = true;
  }
  const diffText = await git(["diff", "--cached", "-U0", "--no-color", "--no-renames", "--no-ext-diff"]);
  const lockBefore = await git(["show", "HEAD:Cargo.lock"], true);
  let lockAfter = "";
  try {
    lockAfter = await readFile("Cargo.lock", "utf8");
  } catch {
    // no lockfile
  }
  return { files, diffText, lockBefore, lockAfter };
}

async function main(argv) {
  const records = await readRecords(resolve(option(argv, "--records-dir", "tools/parity/inbox")));
  if (records.length === 0) throw new Error("there are no records for this run");
  const issuesFile = option(argv, "--issues");
  const issues = issuesFile ? JSON.parse(await readFile(resolve(issuesFile), "utf8")) : {};
  const outDir = resolve(option(argv, "--out-dir", "."));
  const ledgers = {};
  for (const record of records) {
    try {
      ledgers[record.id] = await readFile(join(LEDGER_DIR, `${record.id}.json`), "utf8");
    } catch {
      ledgers[record.id] = null;
    }
  }
  const verdict = evaluate({ ...(await gather()), records, ledgers });
  const autoMergeWanted = option(argv, "--auto-merge", "true") !== "false";
  const pr = renderPullRequest({ records, issues, verdict, runUrl: option(argv, "--run-url", ""), autoMergeWanted });
  const blocked = records.filter((r) => verdict.statuses[r.id] === "blocked").map((r) => issues[r.id]).filter(Number.isInteger);
  await mkdir(outDir, { recursive: true });
  await writeFile(join(outDir, "verdict.json"), `${JSON.stringify({ ...verdict, automerge: verdict.errors.length === 0 && verdict.review.length === 0, blocked_issues: blocked }, null, 2)}\n`);
  await writeFile(join(outDir, "pr-title.txt"), `${pr.title}\n`);
  await writeFile(join(outDir, "pr-body.md"), pr.body);
  await writeFile(join(outDir, "commit-message.txt"), pr.commitMessage);
  for (const error of verdict.errors) process.stdout.write(`error: ${error}\n`);
  for (const reason of verdict.review) process.stdout.write(`review: ${reason}\n`);
  process.stdout.write(`verdict: ${verdict.errors.length > 0 ? "rejected" : verdict.review.length > 0 ? "held for review" : "clean"}\n`);
  if (verdict.errors.length > 0) process.exitCode = 1;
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
    process.stderr.write(`parity guard: ${error && error.message ? error.message : error}\n`);
    process.exitCode = 2;
  });
}
