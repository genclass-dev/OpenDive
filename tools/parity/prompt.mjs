#!/usr/bin/env node
// Builds the prompt file for the coding agent from implement-prompt.md and the run's records.
//
// Invariants: Node 22 or later, no dependencies. Records are embedded as JSON in which <, >, &
// and backticks are escaped, so upstream text cannot close the data block or open markup; every
// upstream string is first cut to its limit. The template's own text is never altered. The
// output is a pure function of the template, the records and the issue numbers.
//
// Usage: node tools/parity/prompt.mjs --records-dir dir --issues issues.json --out prompt.md
//          [--template tools/parity/implement-prompt.md]

import { realpathSync } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { readRecords } from "./issues.mjs";
import { RECORD_ID } from "./lib/records.mjs";
import { safeJson, safeLine, safeUrl } from "./lib/safe.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));

/** The fields of a record that the agent is shown, each cut to a safe form. */
export function recordForPrompt(record, issue) {
  return {
    id: record.id,
    issue: Number.isInteger(issue) ? issue : null,
    title: safeLine(record.title, 200),
    date: /^\d{4}-\d{2}-\d{2}$/.test(record.date ?? "") ? record.date : null,
    change: record.change === "updated" ? "updated" : "new",
    source_name: safeLine(record.source_name, 120),
    source_url: safeUrl(record.source_url),
    summary: safeLine(record.summary, 900),
    excerpt: safeLine(record.excerpt, 299),
  };
}

/** Fills the template. Throws when the template lacks a placeholder or a record id is unusable. */
export function buildPrompt(template, records, issues = {}) {
  for (const placeholder of ["{{RECORDS_JSON}}", "{{RECORD_IDS}}"]) {
    if (!template.includes(placeholder)) throw new Error(`the template has no ${placeholder}`);
  }
  if (records.length === 0) throw new Error("there are no records to implement");
  for (const record of records) if (!RECORD_ID.test(record.id)) throw new Error("a record has an unusable id");
  const shown = records.map((record) => recordForPrompt(record, issues[record.id]));
  // Function replacements, so that "$" in a record can never act as a replacement pattern.
  return template
    .replace("{{RECORDS_JSON}}", () => safeJson(shown))
    .replace("{{RECORD_IDS}}", () => records.map((r) => r.id).join(", "));
}

function option(argv, name, fallback) {
  const at = argv.indexOf(name);
  if (at < 0) return fallback;
  if (argv[at + 1] === undefined) throw new Error(`${name} needs a value`);
  return argv[at + 1];
}

async function main(argv) {
  const template = await readFile(resolve(option(argv, "--template", join(HERE, "implement-prompt.md"))), "utf8");
  const records = await readRecords(resolve(option(argv, "--records-dir", join(HERE, "inbox"))));
  let issues = {};
  const issuesFile = option(argv, "--issues");
  if (issuesFile) issues = JSON.parse(await readFile(resolve(issuesFile), "utf8"));
  const out = option(argv, "--out");
  if (!out) throw new Error("--out is required");
  await writeFile(resolve(out), buildPrompt(template, records, issues));
  process.stdout.write(`prompt for ${records.length} record(s) written\n`);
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
    process.stderr.write(`parity prompt: ${error && error.message ? error.message : error}\n`);
    process.exitCode = 2;
  });
}
