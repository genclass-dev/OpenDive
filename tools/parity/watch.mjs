#!/usr/bin/env node
// The Skydive parity watcher: reads the public sources listed in sources.json, compares them
// with the last seen state and writes one feature record per new or changed entry that mentions
// Skydive.
//
// Invariants: Node 22 or later, no dependencies. One request per source per run. A source that
// fails is reported and skipped; the run goes on and exits 0. The state holds hashes and HTTP
// validators only, never upstream text, and is rewritten only when it changed, with sorted keys,
// so an unchanged world gives a byte-identical file. With the same pages, state and --now, the
// records are byte-identical. --dry-run writes nothing at all.
//
// Usage: node tools/parity/watch.mjs [--dry-run] [--baseline] [--only id,id] [--state file]
//          [--inbox dir] [--sources file] [--report file.json] [--summary file.md]
//          [--max-records n] [--now iso-time] [--json]

import { realpathSync } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { createClient } from "./lib/http.mjs";
import { parseSource } from "./lib/parse.mjs";
import { RECORD_ID, buildRecord, fingerprint } from "./lib/records.mjs";
import { countMatches } from "./lib/text.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const KINDS = new Set(["feed", "markdown", "html", "sitemap"]);

/** After this many failed runs in a row a source is listed as broken in the report. */
export const BROKEN_AFTER = 12;

function sortKeys(value) {
  if (Array.isArray(value)) return value.map(sortKeys);
  if (value && typeof value === "object") {
    const out = {};
    for (const key of Object.keys(value).sort()) out[key] = sortKeys(value[key]);
    return out;
  }
  return value;
}

/** The exact bytes a state object is stored as. */
export function serializeState(state) {
  return `${JSON.stringify(sortKeys(state), null, 2)}\n`;
}

/** Checks a sources file and returns a list of problems (empty when it is usable). */
export function validateConfig(config) {
  const problems = [];
  if (!config || typeof config !== "object") return ["the sources file is not an object"];
  if (typeof config.userAgent !== "string" || config.userAgent.length < 3) problems.push("userAgent is missing");
  if (typeof config.robotsToken !== "string" || !/^[a-z][a-z0-9-]*$/i.test(config.robotsToken)) problems.push("robotsToken is missing");
  if (!Array.isArray(config.keywords) || config.keywords.length === 0) problems.push("keywords is empty");
  if (!Array.isArray(config.sources)) return [...problems, "sources is not a list"];
  const ids = new Set();
  for (const source of config.sources) {
    const name = source && source.id ? source.id : "(no id)";
    if (!source || typeof source.id !== "string" || !/^[a-z0-9][a-z0-9-]{1,40}$/.test(source.id)) problems.push(`${name}: bad id`);
    else if (ids.has(source.id)) problems.push(`${name}: duplicate id`);
    else ids.add(source.id);
    if (!source || typeof source.note !== "string" || source.note.length === 0) problems.push(`${name}: note is missing`);
    if (!source || source.enabled === false) continue;
    if (!KINDS.has(source.kind)) problems.push(`${name}: unknown kind ${source.kind}`);
    if (source.role !== "feature" && source.role !== "hint") problems.push(`${name}: role must be feature or hint`);
    if (source.match !== "keyword" && source.match !== "all") problems.push(`${name}: match must be keyword or all`);
    if (typeof source.name !== "string" || source.name.length === 0) problems.push(`${name}: name is missing`);
    if (source.categories !== undefined && !(Array.isArray(source.categories) && source.categories.every((c) => typeof c === "string"))) {
      problems.push(`${name}: categories must be a list of names`);
    }
    try {
      const url = new URL(source.url);
      // Plain http is accepted for the loopback address only, which the tests use.
      const loopback = url.protocol === "http:" && (url.hostname === "127.0.0.1" || url.hostname === "localhost");
      if (url.protocol !== "https:" && !loopback) problems.push(`${name}: url must be https`);
    } catch {
      problems.push(`${name}: bad url`);
    }
  }
  return problems;
}

/**
 * Runs the watcher once, without touching the file system.
 *
 * Returns { state, records, report }. `state` is the next state (the input is not modified),
 * `records` are the feature records to deliver, `report` says what happened to every source.
 * `baseline: true` records everything as seen and delivers nothing.
 */
export async function run({
  config,
  state,
  fetchImpl = globalThis.fetch,
  sleep,
  now = () => new Date(),
  only = null,
  baseline = false,
  maxRecords = 12,
}) {
  const client = createClient({ fetchImpl, userAgent: config.userAgent, token: config.robotsToken, sleep });
  const detectedAt = `${now().toISOString().slice(0, 19)}Z`;
  const next = { version: 1, sources: {} };
  for (const [id, value] of Object.entries(state?.sources ?? {})) next.sources[id] = structuredClone(value);

  const records = [];
  const report = { detected_at: detectedAt, baseline, sources: [], hints: [], broken: [], deferred: 0, requests: 0 };

  for (const source of config.sources) {
    if (only && !only.includes(source.id)) continue;
    if (source.enabled === false) {
      report.sources.push({ id: source.id, status: "disabled", detail: source.note });
      continue;
    }
    const keywords = Array.isArray(source.keywords) && source.keywords.length > 0 ? source.keywords : config.keywords;
    const previous = next.sources[source.id] ?? {};
    const items = { ...(previous.items ?? {}) };

    const fail = (status, detail) => {
      const fails = (previous.fails ?? 0) + 1;
      next.sources[source.id] = { ...previous, items, fails };
      report.sources.push({ id: source.id, status, detail, fails });
      if (fails >= BROKEN_AFTER) report.broken.push({ id: source.id, detail, fails });
    };

    const response = await client.get(source.url, { etag: previous.etag, lastModified: previous.lastModified });
    if (response.status === "disallowed") {
      fail("skipped", response.reason);
      continue;
    }
    if (response.status === "error") {
      fail("failed", response.reason);
      continue;
    }
    if (response.status === "not-modified") {
      next.sources[source.id] = { ...previous, items };
      delete next.sources[source.id].fails;
      report.sources.push({ id: source.id, status: "unchanged", detail: "not modified since the last run" });
      continue;
    }

    const entries = parseSource(source.kind, response.body).filter((entry) => !entry.empty);
    if (entries.length === 0) {
      fail("failed", "the page was fetched but nothing could be read from it (layout change?)");
      continue;
    }

    const wanted = Array.isArray(source.categories) ? source.categories.map((c) => c.toLowerCase()) : null;
    const inScope = wanted ? entries.filter((entry) => (entry.categories ?? []).some((c) => wanted.includes(c.toLowerCase()))) : entries;
    const candidates = source.match === "all" ? inScope : inScope.filter((entry) => countMatches(entry.text, keywords) > 0);
    let fresh = 0;
    let deferred = 0;
    for (const entry of candidates) {
      const print = fingerprint(entry);
      const before = items[entry.key];
      if (before && before.h === print.h) continue;
      const change = before ? "updated" : "new";
      if (baseline) {
        items[entry.key] = print;
        continue;
      }
      if (source.role === "hint") {
        items[entry.key] = print;
        report.hints.push({ source: source.id, change, title: entry.title.slice(0, 200), url: entry.url || source.page || source.url, date: entry.date ?? null });
        fresh += 1;
        continue;
      }
      if (records.length >= maxRecords) {
        // Not stored as seen, so the next run delivers it.
        deferred += 1;
        continue;
      }
      const record = buildRecord({ source, entry, change, previous: before, keywords, detectedAt });
      if (!RECORD_ID.test(record.id)) {
        deferred += 1;
        continue;
      }
      items[entry.key] = print;
      records.push(record);
      fresh += 1;
    }

    const stored = { items };
    // Validators are kept only when everything was handled; otherwise a 304 next time would hide
    // the entries that were put off.
    if (deferred === 0) {
      if (response.etag) stored.etag = response.etag;
      if (response.lastModified) stored.lastModified = response.lastModified;
    }
    next.sources[source.id] = stored;
    report.deferred += deferred;
    report.sources.push({
      id: source.id,
      status: "ok",
      detail: `${entries.length} entries read, ${candidates.length} relevant, ${fresh} new or changed${deferred > 0 ? `, ${deferred} put off to the next run` : ""}`,
      entries: entries.length,
      relevant: candidates.length,
      fresh,
      deferred,
    });
  }

  report.requests = client.requestCount();
  report.records = records.map((record) => record.id);
  return { state: next, records, report };
}

/** The run report as Markdown, for a job summary. Contains titles and addresses, never page text. */
export function renderSummary(report, records) {
  const cell = (value) => String(value ?? "").replace(/[|\r\n`<>]/g, " ");
  const lines = ["## Skydive parity watcher", "", `Run at ${report.detected_at}${report.baseline ? " (baseline: nothing delivered)" : ""}. Requests made: ${report.requests}.`, ""];
  lines.push("| source | result | detail |", "|---|---|---|");
  for (const source of report.sources) lines.push(`| ${cell(source.id)} | ${cell(source.status)} | ${cell(source.detail)} |`);
  lines.push("", `New feature records: ${records.length}${report.deferred > 0 ? ` (${report.deferred} more put off to the next run)` : ""}.`);
  for (const record of records) lines.push(`- ${cell(record.id)}: ${cell(record.title)}`);
  if (report.hints.length > 0) {
    lines.push("", "Hints (no issue is opened for these):");
    for (const hint of report.hints) lines.push(`- ${cell(hint.source)}: ${cell(hint.change)} - ${cell(hint.title)}`);
  }
  if (report.broken.length > 0) {
    lines.push("", "Sources failing for a long time:");
    for (const broken of report.broken) lines.push(`- ${cell(broken.id)}: ${cell(broken.detail)} (${broken.fails} runs)`);
  }
  return `${lines.join("\n")}\n`;
}

function parseArgs(argv) {
  const options = { dryRun: false, baseline: false, json: false, only: null, maxRecords: 12 };
  const valued = { "--only": "only", "--state": "state", "--inbox": "inbox", "--sources": "sources", "--report": "report", "--summary": "summary", "--max-records": "maxRecords", "--now": "now" };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--dry-run") options.dryRun = true;
    else if (arg === "--baseline") options.baseline = true;
    else if (arg === "--json") options.json = true;
    else if (arg === "--help" || arg === "-h") options.help = true;
    else if (valued[arg]) {
      const value = argv[i + 1];
      if (value === undefined) throw new Error(`${arg} needs a value`);
      options[valued[arg]] = value;
      i += 1;
    } else throw new Error(`unknown option ${arg}`);
  }
  if (typeof options.only === "string") options.only = options.only.split(",").map((s) => s.trim()).filter(Boolean);
  options.maxRecords = Number(options.maxRecords);
  if (!Number.isInteger(options.maxRecords) || options.maxRecords < 0) throw new Error("--max-records must be a whole number");
  if (options.now !== undefined && Number.isNaN(Date.parse(options.now))) throw new Error("--now must be an ISO time");
  return options;
}

async function readJson(path, fallback) {
  let text;
  try {
    text = await readFile(path, "utf8");
  } catch (error) {
    if (error && error.code === "ENOENT" && fallback !== undefined) return fallback;
    throw error;
  }
  return JSON.parse(text);
}

async function main(argv) {
  const options = parseArgs(argv);
  if (options.help) {
    process.stdout.write("node tools/parity/watch.mjs [--dry-run] [--baseline] [--only id,id] [--state file] [--inbox dir]\n  [--sources file] [--report file.json] [--summary file.md] [--max-records n] [--now iso-time] [--json]\n");
    return 0;
  }
  const sourcesPath = resolve(options.sources ?? join(HERE, "sources.json"));
  const statePath = resolve(options.state ?? join(HERE, "state.json"));
  const inboxDir = resolve(options.inbox ?? join(HERE, "inbox"));

  const config = await readJson(sourcesPath);
  const problems = validateConfig(config);
  if (problems.length > 0) throw new Error(`sources file: ${problems.join("; ")}`);
  const state = await readJson(statePath, { version: 1, sources: {} });
  const before = serializeState({ version: 1, sources: state.sources ?? {} });

  const fixedNow = options.now !== undefined ? new Date(options.now) : null;
  const result = await run({
    config,
    state,
    only: options.only,
    baseline: options.baseline,
    maxRecords: options.maxRecords,
    now: fixedNow ? () => fixedNow : () => new Date(),
  });

  const summary = renderSummary(result.report, result.records);
  if (options.json) process.stdout.write(`${JSON.stringify({ report: result.report, records: result.records }, null, 2)}\n`);
  else process.stdout.write(summary);

  if (options.dryRun) {
    if (!options.json) process.stdout.write("\nDry run: no file was written.\n");
    return 0;
  }

  const after = serializeState(result.state);
  if (after !== before) {
    await mkdir(dirname(statePath), { recursive: true });
    await writeFile(statePath, after);
  }
  if (result.records.length > 0) await mkdir(inboxDir, { recursive: true });
  for (const record of result.records) {
    await writeFile(join(inboxDir, `${record.id}.json`), `${JSON.stringify(record, null, 2)}\n`);
  }
  if (options.report) {
    await mkdir(dirname(resolve(options.report)), { recursive: true });
    await writeFile(resolve(options.report), `${JSON.stringify(result.report, null, 2)}\n`);
  }
  if (options.summary) {
    await mkdir(dirname(resolve(options.summary)), { recursive: true });
    await writeFile(resolve(options.summary), summary, { flag: "a" });
  }
  return 0;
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
  main(process.argv.slice(2)).then(
    (code) => {
      process.exitCode = code;
    },
    (error) => {
      process.stderr.write(`parity watcher: ${error && error.message ? error.message : error}\n`);
      process.exitCode = 2;
    },
  );
}
