// Tests that keep the workflow files inside their own rules.
//
// Invariants checked: every third-party action is pinned to a full commit id with its version
// in a comment; no runner label ends in "-latest"; nothing runs on pull_request_target; no
// expression is pasted into a script (values reach scripts through `env`); every workflow
// starts from read-only or no permissions and every job that needs more says so itself; and
// the secrets and variables the workflows read are exactly the ones the docs tell a maintainer
// about. The files are read as text, line by line: there is no YAML parser without a
// dependency, and these rules do not need one.

import assert from "node:assert/strict";
import { readdir, readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const WORKFLOWS = join(ROOT, ".github", "workflows");

async function sources() {
  const out = [];
  for (const name of (await readdir(WORKFLOWS)).sort()) {
    if (name.endsWith(".yml")) out.push({ name: `.github/workflows/${name}`, text: await readFile(join(WORKFLOWS, name), "utf8") });
  }
  out.push({ name: ".github/actions/prepare/action.yml", text: await readFile(join(ROOT, ".github", "actions", "prepare", "action.yml"), "utf8") });
  return out;
}

const indentOf = (line) => line.length - line.trimStart().length;

/** The lines of every script in a file: the text under `run:` keys. */
function scriptLines(text) {
  const lines = text.split("\n");
  const out = [];
  for (let i = 0; i < lines.length; i += 1) {
    const match = lines[i].match(/^(\s*)(?:- )?run:\s*(.*)$/);
    if (!match) continue;
    const keyIndent = indentOf(lines[i]) + (lines[i].trimStart().startsWith("- ") ? 2 : 0);
    if (!/^[|>][+-]?\s*$/.test(match[2])) {
      out.push({ number: i + 1, text: match[2] });
      continue;
    }
    for (let j = i + 1; j < lines.length; j += 1) {
      if (lines[j].trim() !== "" && indentOf(lines[j]) <= keyIndent) break;
      out.push({ number: j + 1, text: lines[j] });
    }
  }
  return out;
}

test("workflows: the files that are expected exist", async () => {
  const names = (await sources()).map((s) => s.name);
  assert.deepEqual(names, [".github/workflows/ci.yml", ".github/workflows/parity.yml", ".github/workflows/release.yml", ".github/actions/prepare/action.yml"]);
});

test("workflows: every third-party action is pinned to a commit, with its version beside it", async () => {
  let checked = 0;
  for (const { name, text } of await sources()) {
    for (const [index, line] of text.split("\n").entries()) {
      const match = line.match(/^\s*(?:- )?uses:\s*(\S+)(.*)$/);
      if (!match) continue;
      checked += 1;
      if (match[1].startsWith("./")) continue;
      assert.match(match[1], /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.\/-]+@[0-9a-f]{40}$/, `${name}:${index + 1} is not pinned to a commit: ${match[1]}`);
      assert.match(match[2], /^\s+# v\d+\.\d+\.\d+$/, `${name}:${index + 1} does not name the version in a comment`);
    }
  }
  assert.ok(checked > 20, "the scan found the uses lines");
});

test("workflows: one commit per action across all files", async () => {
  const seen = new Map();
  for (const { name, text } of await sources()) {
    for (const match of text.matchAll(/uses:\s*([A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+)@([0-9a-f]{40})/g)) {
      const action = match[1].toLowerCase();
      if (seen.has(action)) assert.equal(match[2], seen.get(action), `${name} pins ${action} to a second commit`);
      seen.set(action, match[2]);
    }
  }
  assert.ok(seen.size >= 6);
});

test("workflows: runner labels are pinned and known", async () => {
  const known = new Set(["ubuntu-26.04", "macos-26", "macos-15", "windows-2025", "windows-11-arm"]);
  for (const { name, text } of await sources()) {
    const code = text.split("\n").filter((line) => !line.trimStart().startsWith("#")).join("\n");
    assert.ok(!/\b(?:ubuntu|macos|windows)[a-z0-9.-]*-latest\b/.test(code), `${name} uses a -latest label`);
    for (const match of text.matchAll(/^\s*runs-on:\s*(.+)$/gm)) {
      const label = match[1].trim();
      if (label.startsWith("${{")) continue;
      assert.ok(known.has(label), `${name} runs on an unexpected label: ${label}`);
    }
    for (const match of text.matchAll(/^\s*(?:- )?os:\s*\[?(.+?)\]?\s*$/gm)) {
      for (const label of match[1].split(",").map((part) => part.trim())) assert.ok(known.has(label), `${name} has an unexpected matrix label: ${label}`);
    }
  }
});

test("workflows: no expression is pasted into a script, and nothing runs on pull_request_target", async () => {
  let scripts = 0;
  for (const { name, text } of await sources()) {
    assert.ok(!/pull_request_target/.test(text), `${name} uses pull_request_target`);
    for (const line of scriptLines(text)) {
      scripts += 1;
      assert.ok(!line.text.includes("${{"), `${name}:${line.number} pastes an expression into a script: ${line.text.trim()}`);
    }
  }
  assert.ok(scripts > 150, "the scan found the scripts");
});

test("workflows: permissions start closed and each job with a token says what it needs", async () => {
  for (const { name, text } of await sources()) {
    if (!name.includes("/workflows/")) continue;
    const top = text.match(/^permissions:\s*(.*)\n((?:  .*\n)*)/m);
    assert.ok(top, `${name} has no top-level permissions`);
    const body = `${top[1]}\n${top[2]}`.trim();
    assert.ok(body === "{}" || body === "contents: read", `${name} starts with more than read access: ${body}`);
    assert.ok(!/^\s*permissions:\s*write-all/m.test(text), `${name} grants write-all`);
  }
  const parity = await readFile(join(WORKFLOWS, "parity.yml"), "utf8");
  const jobs = parity.slice(parity.indexOf("\njobs:\n")).split(/\n  (?=[a-z_]+:\n)/).slice(1);
  assert.deepEqual(jobs.map((job) => job.slice(0, job.indexOf(":"))), ["ship", "watch", "implement", "verify", "open_pr", "report"]);
  for (const job of jobs) assert.match(job, /\n    permissions:\n/, `the parity job ${job.slice(0, job.indexOf(":"))} does not state its permissions`);
  const implement = jobs.find((job) => job.startsWith("implement:"));
  assert.match(implement, /\n    permissions:\n      contents: read\n    outputs:/, "the job that runs the agent can only read");
  assert.match(implement, /persist-credentials: false/);
  assert.ok(!/PARITY_PUSH_TOKEN|github\.token|GH_TOKEN/.test(implement), "the job that runs the agent holds no token");
  assert.equal((implement.match(/secrets\./g) ?? []).length, 1, "the job that runs the agent reads one secret");
});

test("workflows: the secrets and variables they read are the ones the docs describe", async () => {
  const used = { secrets: new Set(), vars: new Set() };
  for (const { text } of await sources()) {
    for (const match of text.matchAll(/\b(secrets|vars)\.([A-Z][A-Z0-9_]*)/g)) used[match[1]].add(match[2]);
  }
  const docs = `${await readFile(join(ROOT, "docs", "PARITY.md"), "utf8")}\n${await readFile(join(ROOT, "docs", "RELEASING.md"), "utf8")}`;
  for (const kind of ["secrets", "vars"]) {
    for (const name of used[kind]) assert.ok(docs.includes(`\`${name}\``), `the docs do not mention the ${kind === "vars" ? "variable" : "secret"} ${name}`);
  }
  assert.deepEqual([...used.vars].sort(), ["AZURE_SIGNING_ACCOUNT", "AZURE_SIGNING_ENDPOINT", "AZURE_SIGNING_PROFILE", "PARITY_AGENT_CMD", "PARITY_AGENT_KEY_ENV", "PARITY_AUTO_MERGE"]);
  assert.deepEqual(
    [...used.secrets].sort(),
    [
      "APPLE_API_ISSUER_ID",
      "APPLE_API_KEY_ID",
      "APPLE_API_KEY_P8",
      "AZURE_CLIENT_ID",
      "AZURE_SUBSCRIPTION_ID",
      "AZURE_TENANT_ID",
      "MACOS_CERTIFICATE_P12_BASE64",
      "MACOS_CERTIFICATE_PASSWORD",
      "MACOS_SIGNING_IDENTITY",
      "PARITY_AGENT_API_KEY",
      "PARITY_PUSH_TOKEN",
      "TAURI_SIGNING_PRIVATE_KEY",
      "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
      "UPDATE_SIGNING_KEY",
    ],
  );
});

test("workflows: the release and the tools agree on names", async () => {
  const release = await readFile(join(WORKFLOWS, "release.yml"), "utf8");
  const { PLATFORMS, APP_PLATFORMS } = await import("../../release/manifest.mjs");
  // The package names and layouts themselves are checked in tools/release/test/release.test.mjs.
  for (const platform of Object.keys(PLATFORMS)) assert.match(release, new RegExp(`- platform: ${platform}\\n\\s+os: [a-z0-9.-]+\\n\\s+target: [a-z0-9_-]+\\n\\s+binary:`), `release.yml does not build the command line program for ${platform}`);
  for (const platform of APP_PLATFORMS) assert.match(release, new RegExp(`- platform: ${platform}\\n\\s+os: [a-z0-9.-]+\\n\\s+target: [a-z0-9_-]+\\n\\s+bundles:`), `release.yml does not bundle the app for ${platform}`);
  assert.match(release, /opendive-\$VERSION-\$platform\.tar\.gz/);
  assert.match(release, /opendive-\$env:VERSION-\$platform\.zip/);
  const ci = await readFile(join(WORKFLOWS, "ci.yml"), "utf8");
  assert.match(ci, /\n  gate:\n    name: gate\n    if: always\(\)\n    needs: \[lint, test, tools, windows-check, native\]/, "the required check is the job named gate and waits for every other job");
  const parity = await readFile(join(WORKFLOWS, "parity.yml"), "utf8");
  assert.match(parity, /cron: "17 \*\/2 \* \* \*"/, "the watcher runs every two hours");
  assert.match(parity, /uses: \.\/\.github\/workflows\/ci\.yml\n    with:\n      patch-artifact: parity-patch/);
});
