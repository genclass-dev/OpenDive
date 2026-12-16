// Tests for the text helpers, the parsers and the robots.txt rules, on the saved fixture pages.
// Everything here is offline.

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";

import { parseFeed, parseHtml, parseMarkdown, parseSitemap, parseSource } from "../lib/parse.mjs";
import { checkRobots, parseRobots } from "../lib/robots.mjs";
import { countMatches, decodeEntities, excerpt, htmlToText, parseDate, sha256, slug, squash } from "../lib/text.mjs";

const fixture = (name) => readFile(new URL(`./fixtures/${name}`, import.meta.url), "utf8");

test("text: entities, whitespace and slugs", () => {
  assert.equal(decodeEntities("a &amp; b &lt;c&gt; &#39;d&#x27; &nbsp;e &unknown;"), "a & b <c> 'd'  e &unknown;");
  assert.equal(squash("  a\u00a0b \n\t c \u2019 \u2014 "), "a b c ' -");
  assert.equal(slug("Take over, or STOP a task?"), "take-over-or-stop-a-task");
  assert.equal(slug("Cr\u00e8me br\u00fbl\u00e9e"), "creme-brulee");
  assert.equal(slug("!!!"), "x");
  assert.ok(slug("a".repeat(200), 20).length <= 20);
  assert.equal(sha256("abc", 8), "ba7816bf");
});

test("text: dates are read as written, in every form the sources use", () => {
  assert.equal(parseDate("Mon, 14 Dec 2026 18:00:00 GMT"), "2026-12-14");
  assert.equal(parseDate("2026-12-14T19:31:56+00:00"), "2026-12-14");
  assert.equal(parseDate("December 14, 2026"), "2026-12-14");
  assert.equal(parseDate("Jul 9, 2026"), "2026-07-09");
  assert.equal(parseDate("November 26 2024"), "2024-11-26");
  assert.equal(parseDate("Take over or stop a task"), null);
  assert.equal(parseDate("May 40, 2026"), null);
  assert.equal(parseDate(undefined), null);
});

test("text: an excerpt stays under 300 characters and shows the keyword", () => {
  const long = `${"filler words go here. ".repeat(40)}Then Skydive gets a pause control. ${"more filler follows. ".repeat(40)}`;
  const cut = excerpt(long, ["skydive"]);
  assert.ok(cut.length < 300, `length ${cut.length}`);
  assert.match(cut, /Skydive gets a pause control/);
  assert.ok(cut.startsWith("...") && cut.endsWith("..."));
  assert.equal(excerpt("short text", ["skydive"]), "short text");
  assert.equal(countMatches("Skydive, skydive and SKYDIVE", ["skydive"]), 3);
});

test("text: html becomes plain text without scripts or styles", () => {
  const text = htmlToText("<p>One &amp; two</p><script>var skydive = 1;</script><style>.x{}</style><ul><li>three</li><li>four</li></ul>");
  assert.equal(text, "One & two\n- three\n- four");
});

test("feed: RSS items with Markdown, CDATA and escaped HTML bodies", async () => {
  const entries = parseFeed(await fixture("changelog.rss.xml"));
  assert.equal(entries.length, 3);
  const [skydive, app, cli] = entries;
  assert.equal(skydive.key, "https://docs.example.test/changelog/#app-2026-12-14-skydive");
  assert.equal(skydive.title, "Skydive arrives in the desktop app");
  assert.equal(skydive.date, "2026-12-14");
  assert.equal(skydive.url, skydive.key);
  assert.match(skydive.text, /press Escape twice to stop a running task\./);
  assert.equal(countMatches(skydive.text, ["skydive"]), 2, "the title is not repeated in the text");
  assert.doesNotMatch(skydive.text, /\]\(https/, "Markdown link syntax is removed");
  assert.match(app.text, /Tabs can be pinned\./);
  assert.equal(cli.key, "release-991");
  assert.match(cli.text, /A maintenance release & nothing else\./);
  assert.equal(countMatches(app.text, ["skydive"]), 0);
});

test("feed: Atom entries and a Sparkle appcast", async () => {
  const atom = parseFeed(await fixture("videos.atom.xml"));
  assert.equal(atom.length, 2);
  assert.deepEqual(
    { key: atom[0].key, title: atom[0].title, url: atom[0].url, date: atom[0].date },
    { key: "yt:video:AAAAAAAAAAA", title: "Meet Skydive", url: "https://video.example.test/watch?v=AAAAAAAAAAA", date: "2026-12-14" },
  );
  assert.match(atom[0].text, /A short film/);
  const builds = parseFeed(await fixture("appcast.xml"));
  assert.deepEqual(builds.map((b) => [b.key, b.date]), [["26.1212.32238", "2026-12-15"], ["26.1212.21740", "2026-12-14"]]);
});

test("markdown: one entry per heading, code fences are not headings", async () => {
  const entries = parseMarkdown(await fixture("skydive.md"));
  assert.deepEqual(entries.map((e) => e.key), ["skydive", "skydive/access", "skydive/get-started", "skydive/interrupt-and-steer", "skydive/configuration"]);
  assert.equal(entries[2].title, "Skydive / Get started");
  assert.match(entries[2].text, /this line is inside a code fence/);
  assert.match(entries[3].text, /Press Escape twice to stop\./);
});

test("html: only the article is read, and a refetch with new per-request noise is identical", async () => {
  const first = parseHtml(await fixture("help-article.html"));
  const again = parseHtml(await fixture("help-article-refetched.html"));
  assert.deepEqual(again, first, "noise outside the article and the relative 'updated' label must not matter");
  assert.deepEqual(
    first.filter((e) => !e.empty).map((e) => e.key),
    ["using-skydive-on-your-computer", "overview", "overview/availability", "use-it/take-over-or-stop-a-task", "use-it/change-the-shortcut"],
  );
  const all = first.map((e) => e.text).join("\n");
  assert.doesNotMatch(all, /fetchedAt|requestId|Help home|Rendered for request|hours ago/);
  assert.match(first.find((e) => e.key === "overview").text, /reads what is on the screen & acts/);
  assert.match(first.find((e) => e.key === "use-it/take-over-or-stop-a-task").text, /Moving the mouse takes over\./);
  assert.equal(first.find((e) => e.key === "use-it").empty, true, "a heading with no text of its own is marked empty");
});

test("html: release notes entries carry the date of the day they are filed under", async () => {
  const entries = parseHtml(await fixture("release-notes.html")).filter((e) => !e.empty);
  const hit = entries.filter((e) => countMatches(e.text, ["skydive"]) > 0);
  assert.equal(hit.length, 1);
  assert.equal(hit[0].key, "december-14-2026/skydive-in-the-mac-app");
  assert.equal(hit[0].date, "2026-12-14");
  assert.equal(entries.find((e) => e.key === "jul-9-2026/older-entry").date, "2026-07-09");
});

test("sitemap: addresses are listed once", async () => {
  const entries = parseSitemap(await fixture("sitemap.xml"));
  assert.equal(entries.length, 3);
  assert.equal(entries[1].key, "https://cards.example.test/model-b/skydive");
  assert.equal(entries[1].title, "/model-b/skydive");
});

test("parsers never throw on rubbish", () => {
  for (const kind of ["feed", "markdown", "html", "sitemap", "nonsense"]) {
    assert.deepEqual(parseSource(kind, ""), []);
    assert.ok(Array.isArray(parseSource(kind, "<<<>>> \u0000 ]]> <item><title>")));
  }
});

test("robots: the longest rule wins, Allow wins a tie, wildcards and $ work", async () => {
  const groups = parseRobots(await fixture("robots.txt"));
  const check = (path, token = "feed-watcher") => checkRobots(groups, token, path);
  assert.equal(check("/docs/changelog/rss.xml").allowed, true);
  assert.equal(check("/private/notes").allowed, false);
  assert.equal(check("/private/open/page").allowed, true);
  assert.equal(check("/c/announcements/6.rss").allowed, false);
  assert.equal(check("/tag/skydive.rss").allowed, true);
  assert.equal(check("/search?q=x").allowed, false);
  assert.equal(check("/data/list.json").allowed, false);
  assert.equal(check("/data/list.json.html").allowed, true);
  assert.equal(check("/anything").crawlDelay, 2);
  assert.equal(check("/docs/page", "badbot").allowed, false, "a group naming the client replaces the * group");
  assert.deepEqual(checkRobots([], "feed-watcher", "/x"), { allowed: true, crawlDelay: null });
  assert.equal(checkRobots(parseRobots("User-agent: *\nDisallow:\n"), "feed-watcher", "/x").allowed, true);
  assert.equal(checkRobots(parseRobots("User-agent: a\nUser-agent: *\nDisallow: /x\n"), "feed-watcher", "/x/y").allowed, false);
});
