#!/usr/bin/env node
// Opens one tracking issue per feature record, once.
//
// Invariants: Node 22 or later, no dependencies; talks to GitHub only through the `gh` program,
// always with an argument list (never a shell string), so no record text can become a command.
// An issue carries a hidden marker with the record id; a record whose marker already exists on
// any issue, open or closed, is not opened again. Upstream text is passed through safeLine.
//
// Usage: node tools/parity/issues.mjs --records-dir dir --out issues.json
//          [--agent-configured true|false] [--only id,id] [--broken-report report.json]

import { execFile } from "node:child_process";
import { realpathSync } from "node:fs";
import { mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";

import { RECORD_ID } from "./lib/records.mjs";
import { safeLine, safeUrl } from "./lib/safe.mjs";

/** Labels the parity workflow uses: name, colour, description. */
export const LABELS = [
  ["skydive-parity", "1d76db", "An upstream Skydive change found by the parity watcher"],
  ["parity-release", "0e8a16", "A parity pull request that changes behaviour and should be released"],
  ["parity-needs-review", "d93f0b", "A parity pull request that must be read by a person before it merges"],
  ["parity-blocked", "5319e7", "An upstream change that cannot be matched yet"],
  ["parity-watcher", "fbca04", "The parity watcher itself needs attention"],
];

const marker = (id) => `<!-- parity-record: ${id} -->`;

/** The title and body of the tracking issue for one record. */
export function renderIssue(record, { agentConfigured }) {
  const url = safeUrl(record.source_url);
  const next = agentConfigured
    ? "A coding agent is configured for this repository. The parity workflow now asks it to implement this change and opens a pull request that links this issue. If the change cannot be matched, it is recorded as blocked instead."
    : "No coding agent is configured for this repository (the variable PARITY_AGENT_CMD or the secret PARITY_AGENT_API_KEY is missing), so the automation stops here. Implement the change by hand, or set both and run the parity workflow by hand with this record id. See docs/PARITY.md.";
  const body = [
    marker(record.id),
    "A public source that the parity watcher follows changed and mentions Skydive.",
    "",
    "| | |",
    "|---|---|",
    `| Record | \`${record.id}\` |`,
    `| Source | ${safeLine(record.source_name, 120)} |`,
    `| Link | ${url ? `<${url}>` : "not available"} |`,
    `| Upstream date | ${/^\d{4}-\d{2}-\d{2}$/.test(record.date ?? "") ? record.date : "not stated"} |`,
    `| Seen | ${safeLine(record.detected_at, 30)} |`,
    `| Change | ${record.change === "updated" ? "an existing entry changed" : "new entry"} |`,
    "",
    "**Watcher's summary**",
    "",
    safeLine(record.summary, 900),
    "",
    "**Excerpt** (quoted from the source, fewer than 300 characters)",
    "",
    `> ${safeLine(record.excerpt, 299)}`,
    "",
    "**What happens next**",
    "",
    next,
    "",
    "OpenDive matches behaviour that is described in public notes. It never copies OpenAI code, text or assets.",
    "",
  ].join("\n");
  return { title: `Skydive parity: ${safeLine(record.title, 100)}`, body };
}

/** Reads every record file in a directory; files that are not valid records are skipped. */
export async function readRecords(dir, only = null) {
  const records = [];
  let names = [];
  try {
    names = (await readdir(dir)).filter((n) => n.endsWith(".json")).sort();
  } catch (error) {
    if (!error || error.code !== "ENOENT") throw error;
  }
  for (const name of names) {
    const id = name.slice(0, -5);
    if (!RECORD_ID.test(id) || (only && !only.includes(id))) continue;
    try {
      const record = JSON.parse(await readFile(join(dir, name), "utf8"));
      if (record && record.id === id) records.push(record);
    } catch {
      // not a record
    }
  }
  return records;
}

/**
 * Makes sure every record has an issue and returns { id: issue number }.
 * `gh(args)` runs the GitHub command line program and resolves to its standard output.
 */
export async function ensureIssues({ records, gh, agentConfigured, workDir }) {
  const numbers = {};
  if (records.length === 0) return numbers;
  for (const [name, color, description] of LABELS) {
    await gh(["label", "create", name, "--color", color, "--description", description, "--force"]);
  }
  const listed = JSON.parse(await gh(["issue", "list", "--label", "skydive-parity", "--state", "all", "--limit", "1000", "--json", "number,body"]));
  for (const record of records) {
    const existing = listed.find((issue) => typeof issue.body === "string" && issue.body.includes(marker(record.id)));
    if (existing) {
      numbers[record.id] = existing.number;
      continue;
    }
    const issue = renderIssue(record, { agentConfigured });
    const bodyFile = join(workDir, `${record.id}.md`);
    await writeFile(bodyFile, issue.body);
    const out = await gh(["issue", "create", "--title", issue.title, "--body-file", bodyFile, "--label", "skydive-parity"]);
    const number = Number((out.trim().match(/\/issues\/(\d+)\s*$/) ?? [])[1]);
    if (!Number.isInteger(number)) throw new Error(`could not read the issue number from: ${out.trim().slice(0, 200)}`);
    numbers[record.id] = number;
  }
  return numbers;
}

/**
 * Opens one issue labelled parity-watcher when the report lists sources that have failed for a
 * long time, unless such an issue is already open. Returns the issue number, or null.
 */
export async function ensureWatcherIssue({ report, gh, workDir }) {
  const broken = Array.isArray(report?.broken) ? report.broken : [];
  if (broken.length === 0) return null;
  const [name, color, description] = LABELS.find((label) => label[0] === "parity-watcher");
  await gh(["label", "create", name, "--color", color, "--description", description, "--force"]);
  const open = JSON.parse(await gh(["issue", "list", "--label", name, "--state", "open", "--limit", "5", "--json", "number"]));
  if (open.length > 0) return open[0].number;
  const body = [
    "The parity watcher could not read these sources for many runs in a row. Until this is fixed, changes announced only there are missed.",
    "",
    "| source | last problem | failed runs |",
    "|---|---|---|",
    ...broken.map((b) => `| ${safeLine(b.id, 60)} | ${safeLine(b.detail, 200)} | ${Number(b.fails) || 0} |`),
    "",
    "Usual causes: the page moved (update `tools/parity/sources.json`), its layout changed (update the parser and its fixture), or the host blocks requests from GitHub's runners (run the watcher elsewhere; see docs/PARITY.md). Close this issue once the source reads again.",
    "",
  ].join("\n");
  const bodyFile = join(workDir, "watcher-broken.md");
  await writeFile(bodyFile, body);
  const out = await gh(["issue", "create", "--title", "Parity watcher: a source keeps failing", "--body-file", bodyFile, "--label", name]);
  const number = Number((out.trim().match(/\/issues\/(\d+)\s*$/) ?? [])[1]);
  return Number.isInteger(number) ? number : null;
}

function option(argv, name, fallback) {
  const at = argv.indexOf(name);
  if (at < 0) return fallback;
  if (argv[at + 1] === undefined) throw new Error(`${name} needs a value`);
  return argv[at + 1];
}

async function main(argv) {
  const recordsDir = resolve(option(argv, "--records-dir", "tools/parity/inbox"));
  const out = resolve(option(argv, "--out", "issues.json"));
  const agentConfigured = option(argv, "--agent-configured", "false") === "true";
  const onlyText = option(argv, "--only", "");
  const only = onlyText ? onlyText.split(",").map((s) => s.trim()).filter((s) => RECORD_ID.test(s)) : null;
  const records = await readRecords(recordsDir, only);
  const run = promisify(execFile);
  const gh = async (args) => (await run("gh", args, { maxBuffer: 64 * 1024 * 1024 })).stdout;
  const workDir = await mkdtemp(join(tmpdir(), "parity-issues-"));
  try {
    const numbers = await ensureIssues({ records, gh, agentConfigured, workDir });
    const brokenReport = option(argv, "--broken-report");
    if (brokenReport) {
      const watcherIssue = await ensureWatcherIssue({ report: JSON.parse(await readFile(resolve(brokenReport), "utf8")), gh, workDir });
      if (watcherIssue !== null) process.stdout.write(`#${watcherIssue} parity watcher needs attention\n`);
    }
    await writeFile(out, `${JSON.stringify(numbers, null, 2)}\n`);
    for (const [id, number] of Object.entries(numbers)) process.stdout.write(`#${number} ${id}\n`);
  } finally {
    await rm(workDir, { recursive: true, force: true });
  }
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
    process.stderr.write(`parity issues: ${error && error.message ? error.message : error}\n`);
    process.exitCode = 2;
  });
}
