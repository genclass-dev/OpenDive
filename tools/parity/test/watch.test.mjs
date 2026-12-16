// Tests for the polite client and for whole watcher runs, with a fake fetch that serves the
// fixture pages, plus two runs of the real command line against a server on the loopback address.
// Nothing here reaches the internet.

import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import { createClient } from "../lib/http.mjs";
import { RECORD_ID } from "../lib/records.mjs";
import { BROKEN_AFTER, renderSummary, run, serializeState, validateConfig } from "../watch.mjs";

const fixture = (name) => readFile(new URL(`./fixtures/${name}`, import.meta.url), "utf8");
const WATCH = fileURLToPath(new URL("../watch.mjs", import.meta.url));
const NOW = () => new Date("2026-12-15T12:00:00Z");

/** A fetch stand-in: `routes` maps an address to { status, body, headers } or to a function. */
function fakeFetch(routes) {
  const calls = [];
  const impl = async (url, init = {}) => {
    calls.push({ url: String(url), headers: init.headers ?? {} });
    let route = routes[String(url)];
    if (typeof route === "function") route = route(init);
    if (route === undefined) {
      // Unknown robots.txt files are "not found"; any other unknown address is a test mistake.
      if (String(url).endsWith("/robots.txt")) return new Response("", { status: 404 });
      throw new Error(`unexpected request to ${url}`);
    }
    if (route.throws) throw new TypeError(route.throws);
    const status = route.status ?? 200;
    const body = status === 304 || status === 204 ? null : (route.body ?? "");
    return new Response(body, { status, headers: route.headers ?? {} });
  };
  return { impl, calls };
}

const noSleep = async () => {};

function config(sources) {
  return {
    userAgent: "Mozilla/5.0 (compatible; feed-watcher/1.0)",
    robotsToken: "feed-watcher",
    keywords: ["skydive"],
    sources: sources.map((s) => ({ role: "feature", match: "keyword", note: "test", name: `the ${s.id} source`, ...s })),
  };
}

const CHANGELOG = { id: "changelog", url: "https://docs.example.test/changelog/rss.xml", kind: "feed" };
const DOCS = { id: "docs", url: "https://docs.example.test/features/skydive.md", page: "https://docs.example.test/features/skydive", kind: "markdown", match: "all" };
const HELP = { id: "help", url: "https://help.example.test/articles/1", kind: "html", match: "all" };
const NOTES = { id: "notes", url: "https://help.example.test/articles/2", kind: "html" };
const BUILDS = { id: "builds", url: "https://cdn.example.test/appcast.xml", kind: "feed", role: "hint", match: "all" };

test("client: robots.txt disallow is honoured and the page is never requested", async () => {
  const { impl, calls } = fakeFetch({ "https://forum.example.test/robots.txt": { body: await fixture("robots.txt") } });
  const client = createClient({ fetchImpl: impl, userAgent: "ua", token: "feed-watcher", sleep: noSleep });
  const result = await client.get("https://forum.example.test/c/announcements/6.rss");
  assert.equal(result.status, "disallowed");
  assert.match(result.reason, /robots\.txt disallows/);
  assert.deepEqual(calls.map((c) => c.url), ["https://forum.example.test/robots.txt"]);
});

test("client: sends the configured User-Agent, waits the crawl delay, reads robots.txt once per host", async () => {
  const sleeps = [];
  const { impl, calls } = fakeFetch({
    "https://docs.example.test/robots.txt": { body: "User-agent: *\nCrawl-delay: 2\n" },
    "https://docs.example.test/a": { body: "a", headers: { etag: '"v1"', "last-modified": "Mon, 14 Dec 2026 00:00:00 GMT" } },
    "https://docs.example.test/b": { body: "b" },
  });
  const client = createClient({ fetchImpl: impl, userAgent: "Mozilla/5.0 (compatible; feed-watcher/1.0)", token: "feed-watcher", sleep: async (ms) => sleeps.push(ms) });
  const a = await client.get("https://docs.example.test/a");
  const b = await client.get("https://docs.example.test/b");
  assert.deepEqual([a.status, a.body, a.etag, a.lastModified], ["ok", "a", '"v1"', "Mon, 14 Dec 2026 00:00:00 GMT"]);
  assert.equal(b.body, "b");
  assert.deepEqual(calls.map((c) => c.url), ["https://docs.example.test/robots.txt", "https://docs.example.test/a", "https://docs.example.test/b"]);
  assert.ok(calls.every((c) => c.headers["user-agent"] === "Mozilla/5.0 (compatible; feed-watcher/1.0)"));
  assert.deepEqual(sleeps, [2000, 2000], "one wait before each later request to the same host, as long as robots.txt asks for");
  assert.equal(client.requestCount(), 3);
});

test("client: conditional requests, redirects checked against the new host's rules, and failures as values", async () => {
  const { impl, calls } = fakeFetch({
    "https://a.example.test/feed": (init) => (init.headers["if-none-match"] === '"v1"' ? { status: 304 } : { body: "fresh" }),
    "https://a.example.test/moved": { status: 301, headers: { location: "https://b.example.test/private/x" } },
    "https://a.example.test/moved-ok": { status: 302, headers: { location: "/feed" } },
    "https://b.example.test/robots.txt": { body: "User-agent: *\nDisallow: /private/\n" },
    "https://a.example.test/gone": { status: 404 },
    "https://a.example.test/down": { throws: "fetch failed" },
    "https://a.example.test/huge": { body: "x".repeat(5000) },
    "https://c.example.test/robots.txt": { status: 503 },
    "https://c.example.test/page": { body: "never read" },
  });
  const client = createClient({ fetchImpl: impl, userAgent: "ua", token: "feed-watcher", sleep: noSleep, maxBytes: 1000 });
  assert.equal((await client.get("https://a.example.test/feed", { etag: '"v1"' })).status, "not-modified");
  assert.equal((await client.get("https://a.example.test/feed", { etag: '"old"' })).body, "fresh");
  assert.deepEqual(await client.get("https://a.example.test/moved"), { status: "disallowed", reason: "robots.txt disallows /private/x" });
  const followed = await client.get("https://a.example.test/moved-ok");
  assert.deepEqual([followed.status, followed.body, followed.finalUrl], ["ok", "fresh", "https://a.example.test/feed"]);
  assert.deepEqual(await client.get("https://a.example.test/gone"), { status: "error", reason: "HTTP 404" });
  assert.match((await client.get("https://a.example.test/down")).reason, /fetch failed/);
  assert.match((await client.get("https://a.example.test/huge")).reason, /larger than 1000 bytes/);
  const blocked = await client.get("https://c.example.test/page");
  assert.deepEqual(blocked, { status: "disallowed", reason: "robots.txt answered 503" });
  assert.ok(!calls.some((c) => c.url === "https://c.example.test/page"), "a host whose robots.txt is down is left alone");
  assert.deepEqual(await client.get("ftp://a.example.test/x"), { status: "disallowed", reason: "unsupported scheme ftp:" });
});

test("run: first sight of a Skydive item gives one record with the required fields", async () => {
  const { impl, calls } = fakeFetch({ [CHANGELOG.url]: { body: await fixture("changelog.rss.xml"), headers: { etag: '"c1"' } } });
  const result = await run({ config: config([CHANGELOG]), state: { version: 1, sources: {} }, fetchImpl: impl, sleep: noSleep, now: NOW });
  assert.equal(result.records.length, 1, "the two items that do not mention Skydive are ignored");
  const record = result.records[0];
  assert.match(record.id, RECORD_ID);
  assert.match(record.id, /^changelog--app-2026-12-14-skydive--[0-9a-f]{10}$/);
  assert.equal(record.title, "Skydive arrives in the desktop app");
  assert.equal(record.date, "2026-12-14");
  assert.equal(record.detected_at, "2026-12-15T12:00:00Z");
  assert.equal(record.change, "new");
  assert.equal(record.source_url, "https://docs.example.test/changelog/#app-2026-12-14-skydive");
  assert.ok(record.excerpt.length < 300 && /Skydive/.test(record.excerpt));
  assert.match(record.summary, /^A new item dated 2026-12-14 appeared in the changelog source\. It mentions skydive 2 times\./);
  assert.match(record.summary, /voice input/);
  assert.ok(record.summary.split(/(?<=\.)\s/).length <= 4, "the summary is a few sentences");
  assert.ok(!record.summary.includes("hand a task on your Mac"), "the summary is not a copy of the page");
  assert.equal(result.state.sources.changelog.etag, '"c1"');
  assert.equal(calls.filter((c) => c.url === CHANGELOG.url).length, 1, "one request per source per run");
  assert.equal(result.report.sources[0].status, "ok");
});

test("run: a second run over the same pages delivers nothing and leaves the state bytes alone", async () => {
  const routes = {
    [CHANGELOG.url]: { body: await fixture("changelog.rss.xml") },
    [DOCS.url]: { body: await fixture("skydive.md") },
    [HELP.url]: { body: await fixture("help-article.html") },
    [NOTES.url]: { body: await fixture("release-notes.html") },
  };
  const cfg = config([CHANGELOG, DOCS, HELP, NOTES]);
  const first = await run({ config: cfg, state: { version: 1, sources: {} }, fetchImpl: fakeFetch(routes).impl, sleep: noSleep, now: NOW });
  assert.deepEqual(
    first.records.map((r) => r.source),
    ["changelog", "docs", "docs", "docs", "docs", "docs", "help", "help", "help", "help", "help", "notes"],
  );
  // The help page is served again with different per-request noise.
  routes[HELP.url] = { body: await fixture("help-article-refetched.html") };
  const second = await run({ config: cfg, state: first.state, fetchImpl: fakeFetch(routes).impl, sleep: noSleep, now: () => new Date("2026-12-16T00:00:00Z") });
  assert.deepEqual(second.records, []);
  assert.equal(serializeState(second.state), serializeState(first.state));
  assert.ok(!serializeState(first.state).includes("Escape"), "the state holds hashes, not page text");
});

test("run: the same inputs give byte-identical records", async () => {
  const routes = { [DOCS.url]: { body: await fixture("skydive.md") }, [NOTES.url]: { body: await fixture("release-notes.html") } };
  const once = await run({ config: config([DOCS, NOTES]), state: { version: 1, sources: {} }, fetchImpl: fakeFetch(routes).impl, sleep: noSleep, now: NOW });
  const twice = await run({ config: config([DOCS, NOTES]), state: { version: 1, sources: {} }, fetchImpl: fakeFetch(routes).impl, sleep: noSleep, now: NOW });
  assert.equal(JSON.stringify(once.records), JSON.stringify(twice.records));
  assert.equal(new Set(once.records.map((r) => r.id)).size, once.records.length, "ids are unique");
});

test("run: an edit gives an 'updated' record that quotes only what is new", async () => {
  const cfg = config([CHANGELOG, DOCS, HELP]);
  const before = {
    [CHANGELOG.url]: { body: await fixture("changelog.rss.xml") },
    [DOCS.url]: { body: await fixture("skydive.md") },
    [HELP.url]: { body: await fixture("help-article.html") },
  };
  const base = await run({ config: cfg, state: { version: 1, sources: {} }, fetchImpl: fakeFetch(before).impl, sleep: noSleep, now: NOW, baseline: true });
  assert.deepEqual(base.records, [], "a baseline run delivers nothing");
  assert.equal(Object.keys(base.state.sources.docs.items).length, 5);

  const after = {
    [CHANGELOG.url]: { body: await fixture("changelog-later.rss.xml") },
    [DOCS.url]: { body: await fixture("skydive-later.md") },
    [HELP.url]: { body: await fixture("help-article-edited.html") },
  };
  const next = await run({ config: cfg, state: base.state, fetchImpl: fakeFetch(after).impl, sleep: noSleep, now: NOW });
  const byId = Object.fromEntries(next.records.map((r) => [`${r.source}:${r.change}:${r.title}`, r]));
  assert.deepEqual(Object.keys(byId).sort(), [
    "changelog:new:Skydive learns to pause before sending",
    "changelog:updated:Skydive arrives in the desktop app",
    "docs:new:Skydive / Windows",
    "docs:updated:Skydive / Interrupt and steer",
    "help:updated:Use it / Change the shortcut",
  ]);
  const steer = byId["docs:updated:Skydive / Interrupt and steer"];
  assert.equal(steer.excerpt, "A new Pause button holds the task without ending it.");
  assert.match(steer.summary, /changed: 1 sentence is new or reworded\./);
  assert.equal(steer.source_url, "https://docs.example.test/features/skydive");
  assert.equal(steer.date, null);
  assert.equal(byId["help:updated:Use it / Change the shortcut"].excerpt, "You can now set a second shortcut for typing only.");
  assert.match(byId["changelog:updated:Skydive arrives in the desktop app"].excerpt, /^Typing works too/);
  assert.match(byId["docs:new:Skydive / Windows"].summary, /Windows/);
  assert.notEqual(steer.id, byId["docs:new:Skydive / Windows"].id);
});

test("run: a failing source is reported and skipped, the others still run", async () => {
  const { impl } = fakeFetch({
    [CHANGELOG.url]: { status: 500 },
    [DOCS.url]: { throws: "fetch failed" },
    [HELP.url]: { body: "<html><body></body></html>" },
    "https://help.example.test/robots.txt": { body: "User-agent: *\nDisallow: /articles/2\n" },
    [NOTES.url]: { body: "never read" },
    [BUILDS.url]: { body: await fixture("appcast.xml") },
  });
  const result = await run({ config: config([CHANGELOG, DOCS, HELP, NOTES, BUILDS]), state: { version: 1, sources: {} }, fetchImpl: impl, sleep: noSleep, now: NOW });
  assert.deepEqual(result.report.sources.map((s) => [s.id, s.status]), [["changelog", "failed"], ["docs", "failed"], ["help", "failed"], ["notes", "skipped"], ["builds", "ok"]]);
  assert.match(result.report.sources[0].detail, /HTTP 500/);
  assert.match(result.report.sources[2].detail, /nothing could be read/);
  assert.match(result.report.sources[3].detail, /robots\.txt disallows/);
  assert.deepEqual(result.records, [], "hint sources never produce records");
  assert.deepEqual(result.report.hints.map((h) => h.title), ["26.1212.32238", "26.1212.21740"]);
  assert.equal(result.state.sources.changelog.fails, 1);
  const text = renderSummary(result.report, result.records);
  assert.match(text, /\| changelog \| failed \| HTTP 500 \|/);
  assert.match(text, /Hints \(no issue is opened for these\)/);
});

test("run: a source that keeps failing is listed as broken, and a success clears the count", async () => {
  const cfg = config([CHANGELOG]);
  let state = { version: 1, sources: {} };
  let report;
  for (let i = 0; i < BROKEN_AFTER; i += 1) {
    ({ state, report } = await run({ config: cfg, state, fetchImpl: fakeFetch({ [CHANGELOG.url]: { status: 403 } }).impl, sleep: noSleep, now: NOW }));
    assert.equal(report.broken.length, i + 1 >= BROKEN_AFTER ? 1 : 0);
  }
  assert.equal(state.sources.changelog.fails, BROKEN_AFTER);
  ({ state, report } = await run({ config: cfg, state, fetchImpl: fakeFetch({ [CHANGELOG.url]: { body: await fixture("changelog.rss.xml") } }).impl, sleep: noSleep, now: NOW }));
  assert.equal(state.sources.changelog.fails, undefined);
  assert.deepEqual(report.broken, []);
});

test("run: more records than the limit are put off, not lost, and no validator hides them", async () => {
  const routes = { [DOCS.url]: { body: await fixture("skydive.md"), headers: { etag: '"d1"' } } };
  const cfg = config([DOCS]);
  const first = await run({ config: cfg, state: { version: 1, sources: {} }, fetchImpl: fakeFetch(routes).impl, sleep: noSleep, now: NOW, maxRecords: 2 });
  assert.equal(first.records.length, 2);
  assert.equal(first.report.deferred, 3);
  assert.equal(first.state.sources.docs.etag, undefined, "the ETag is not stored while entries are waiting");
  const second = await run({ config: cfg, state: first.state, fetchImpl: fakeFetch(routes).impl, sleep: noSleep, now: NOW, maxRecords: 10 });
  assert.equal(second.records.length, 3);
  assert.equal(second.state.sources.docs.etag, '"d1"');
  const ids = [...first.records, ...second.records].map((r) => r.id);
  assert.equal(new Set(ids).size, 5);
});

test("run: a stored ETag is sent, and a 304 leaves the source untouched", async () => {
  const { impl, calls } = fakeFetch({ [CHANGELOG.url]: (init) => (init.headers["if-none-match"] === '"c1"' ? { status: 304 } : { body: "unexpected" }) });
  const state = { version: 1, sources: { changelog: { etag: '"c1"', items: { k: { h: "0", s: "" } } } } };
  const result = await run({ config: config([CHANGELOG]), state, fetchImpl: impl, sleep: noSleep, now: NOW });
  assert.equal(result.report.sources[0].status, "unchanged");
  assert.equal(serializeState(result.state), serializeState(state));
  assert.equal(calls.find((c) => c.url === CHANGELOG.url).headers["if-none-match"], '"c1"');
});

test("run: a category filter keeps staff posts and drops the rest; --only limits the sources", async () => {
  const feed = `<rss><channel>
    <item><title>Meet Skydive</title><link>https://forum.example.test/t/1</link><guid isPermaLink="false">topic-1</guid><category>Announcements</category><description>Staff post about Skydive.</description><pubDate>Mon, 14 Dec 2026 19:35:00 +0000</pubDate></item>
    <item><title>Please add Skydive for my old laptop</title><link>https://forum.example.test/t/2</link><guid isPermaLink="false">topic-2</guid><category>Feature requests</category><description>User post.</description></item>
  </channel></rss>`;
  const tag = { id: "tag", url: "https://forum.example.test/tag/skydive.rss", kind: "feed", categories: ["announcements"] };
  const { impl, calls } = fakeFetch({ [tag.url]: { body: feed } });
  const result = await run({ config: config([CHANGELOG, tag]), state: { version: 1, sources: {} }, fetchImpl: impl, sleep: noSleep, now: NOW, only: ["tag"] });
  assert.deepEqual(result.records.map((r) => r.title), ["Meet Skydive"]);
  assert.ok(!calls.some((c) => c.url === CHANGELOG.url));
});

test("config: the shipped sources file is valid and every source has a note", async () => {
  const shipped = JSON.parse(await readFile(new URL("../sources.json", import.meta.url), "utf8"));
  assert.deepEqual(validateConfig(shipped), []);
  assert.ok(shipped.sources.filter((s) => s.enabled !== false).length >= 10);
  assert.ok(!/opendive|genclass/i.test(shipped.userAgent), "the User-Agent is generic");
  assert.deepEqual(validateConfig({ userAgent: "x", sources: [{ id: "A", url: "http://x" }] }).length > 0, true);
  const shippedState = JSON.parse(await readFile(new URL("../state.json", import.meta.url), "utf8"));
  assert.equal(serializeState(shippedState), await readFile(new URL("../state.json", import.meta.url), "utf8"), "state.json is stored in canonical form");
});

test("command line: --dry-run writes nothing; a real run writes state and inbox; a rerun changes nothing", async () => {
  const pages = {
    "/robots.txt": ["text/plain", "User-agent: *\nDisallow: /blocked\n"],
    "/changelog/rss.xml": ["application/xml", await fixture("changelog.rss.xml")],
    "/notes": ["text/html", await fixture("release-notes.html")],
    "/blocked": ["text/html", "<article><h1>Skydive</h1><p>never read</p></article>"],
  };
  const hits = [];
  const server = createServer((req, res) => {
    hits.push(`${req.headers["user-agent"]} ${req.url}`);
    const page = pages[req.url];
    if (!page) {
      res.writeHead(404).end();
      return;
    }
    res.writeHead(200, { "content-type": page[0] }).end(page[1]);
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const dir = await mkdtemp(join(tmpdir(), "parity-watch-"));
  try {
    const origin = `http://127.0.0.1:${server.address().port}`;
    const cfg = config([
      { id: "changelog", url: `${origin}/changelog/rss.xml`, kind: "feed" },
      { id: "notes", url: `${origin}/notes`, kind: "html" },
      { id: "blocked", url: `${origin}/blocked`, kind: "html", match: "all" },
      { id: "missing", url: `${origin}/missing`, kind: "feed" },
    ]);
    const sources = join(dir, "sources.json");
    const state = join(dir, "state.json");
    const inbox = join(dir, "inbox");
    await writeFile(sources, JSON.stringify(cfg));
    const cli = (...args) => promisify(execFile)(process.execPath, [WATCH, "--sources", sources, "--state", state, "--inbox", inbox, "--now", "2026-12-15T12:00:00Z", ...args]);

    const dry = await cli("--dry-run");
    assert.match(dry.stdout, /New feature records: 2\./);
    assert.match(dry.stdout, /\| blocked \| skipped \| robots\.txt disallows \/blocked \|/);
    assert.match(dry.stdout, /\| missing \| failed \| HTTP 404 \|/);
    assert.match(dry.stdout, /Dry run: no file was written\./);
    assert.deepEqual(await readdir(dir), ["sources.json"], "a dry run leaves no state and no inbox");
    assert.ok(!hits.some((h) => h.endsWith(" /blocked")), "the disallowed page was never requested");
    assert.ok(hits.every((h) => h.startsWith("Mozilla/5.0 (compatible; feed-watcher/1.0) ")));

    const real = await cli("--report", join(dir, "report.json"), "--summary", join(dir, "summary.md"));
    assert.match(real.stdout, /New feature records: 2\./);
    const files = (await readdir(inbox)).sort();
    assert.equal(files.length, 2);
    const record = JSON.parse(await readFile(join(inbox, files[0]), "utf8"));
    assert.equal(`${record.id}.json`, files[0]);
    assert.deepEqual(Object.keys(record), ["schema", "id", "title", "date", "detected_at", "change", "source", "source_name", "source_url", "summary", "excerpt", "topics", "content_hash"]);
    const report = JSON.parse(await readFile(join(dir, "report.json"), "utf8"));
    assert.deepEqual(report.records.sort(), files.map((f) => f.replace(/\.json$/, "")));
    assert.match(await readFile(join(dir, "summary.md"), "utf8"), /## Skydive parity watcher/);

    const stateBefore = await readFile(state, "utf8");
    const again = await cli("--json");
    assert.deepEqual(JSON.parse(again.stdout).records, []);
    // Only the failure counters of the two sources that cannot be read move.
    const moved = JSON.parse(await readFile(state, "utf8"));
    const kept = JSON.parse(stateBefore);
    assert.deepEqual(moved.sources.changelog, kept.sources.changelog);
    assert.deepEqual(moved.sources.notes, kept.sources.notes);
    assert.equal(moved.sources.missing.fails, 2);
    assert.equal((await readdir(inbox)).length, 2);

    await assert.rejects(cli("--bogus"), /unknown option --bogus/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    await rm(dir, { recursive: true, force: true });
  }
});
