// Parsers for the parity watcher: feeds (RSS 2.0 and Atom), Markdown pages, HTML articles and
// sitemaps all become the same flat list of entries.
//
// An entry is { key, title, url, date, text }: `key` identifies it inside its source and is
// stable across runs, `text` is plain text used for matching, hashing and excerpts.
// Invariants: pure functions of their input; nothing in an entry depends on fetch time (per-request
// values such as relative "updated 3 hours ago" labels are dropped before hashing); a page that
// cannot be understood gives an empty list, never an exception.

import { decodeEntities, htmlToText, markdownToText, parseDate, slug, squash, stripCdata } from "./text.mjs";

function firstTag(xml, names) {
  for (const name of names) {
    const re = new RegExp(`<${name}(?:\\s[^>]*)?>([\\s\\S]*?)</${name}\\s*>`, "i");
    const m = xml.match(re);
    if (m) return stripCdata(m[1]).trim();
  }
  return "";
}

function allTags(xml, name) {
  const re = new RegExp(`<${name}(?:\\s[^>]*)?>([\\s\\S]*?)</${name}\\s*>`, "gi");
  const out = [];
  for (const m of xml.matchAll(re)) out.push(stripCdata(m[1]).trim());
  return out;
}

function atomLink(xml) {
  const links = [...xml.matchAll(/<link\b([^>]*)\/?>/gi)].map((m) => m[1]);
  const pick = links.find((a) => /rel\s*=\s*["']alternate["']/i.test(a)) ?? links.find((a) => !/rel\s*=/i.test(a)) ?? links[0];
  if (!pick) return "";
  const href = pick.match(/href\s*=\s*["']([^"']*)["']/i);
  return href ? decodeEntities(href[1]).trim() : "";
}

function plain(fragment) {
  // Feed bodies are HTML or Markdown, sometimes entity-escaped once more inside the XML.
  const decoded = /&lt;[a-z!/]/i.test(fragment) ? decodeEntities(fragment) : fragment;
  return squash(markdownToText(htmlToText(decoded)));
}

/** Parses an RSS 2.0 or Atom document into entries, in document order. */
export function parseFeed(xml) {
  const doc = String(xml);
  const entries = [];
  const blocks = [...doc.matchAll(/<(item|entry)(?:\s[^>]*)?>([\s\S]*?)<\/\1\s*>/gi)];
  for (const block of blocks) {
    const isAtom = block[1].toLowerCase() === "entry";
    const body = block[2];
    const title = squash(decodeEntities(htmlToText(firstTag(body, ["title"]))));
    const link = isAtom ? atomLink(body) : squash(decodeEntities(firstTag(body, ["link"])));
    const guid = squash(decodeEntities(firstTag(body, isAtom ? ["id"] : ["guid"])));
    const date = parseDate(firstTag(body, isAtom ? ["published", "updated"] : ["pubDate", "dc:date"]));
    const parts = isAtom
      ? [firstTag(body, ["summary"]), firstTag(body, ["content"]), firstTag(body, ["media:description"])]
      : [firstTag(body, ["description"]), firstTag(body, ["content:encoded"])];
    const categories = allTags(body, "category").map((c) => squash(decodeEntities(c))).filter(Boolean);
    // Feeds repeat the title as the description and again as the first heading of the body.
    const bodies = [];
    for (let part of parts.map(plain)) {
      if (title && part.startsWith(`${title} `)) part = part.slice(title.length + 1);
      if (part && part !== title && !bodies.includes(part)) bodies.push(part);
    }
    const text = [title, ...bodies].filter(Boolean).join("\n");
    const key = guid || link || title;
    if (!key) continue;
    entries.push({ key, title: title || key, url: /^https?:\/\//i.test(link) ? link : "", date, text, categories });
  }
  return entries;
}

function sectionsFromLines(lines) {
  // `lines` are either { level, heading } or { text } items, already in reading order.
  const sections = [];
  const path = [];
  let current = { path: [], body: [] };
  const flush = () => {
    // Lines stay separate so that a changed list item or paragraph can be told apart later.
    const body = current.body.join("\n");
    if (current.path.length > 0 || body.length > 0) sections.push({ path: current.path, body });
  };
  for (const line of lines) {
    if (line.level) {
      flush();
      while (path.length > 0 && path[path.length - 1].level >= line.level) path.pop();
      path.push({ level: line.level, heading: line.heading });
      current = { path: path.map((p) => p.heading), body: [] };
    } else {
      current.body.push(line.text);
    }
  }
  flush();
  return sections;
}

function entriesFromSections(sections) {
  const seen = new Map();
  const entries = [];
  for (const section of sections) {
    const title = section.path.length > 0 ? section.path.join(" / ") : "(introduction)";
    let key = section.path.length > 0 ? section.path.map((p) => slug(p, 40)).join("/") : "intro";
    const count = (seen.get(key) ?? 0) + 1;
    seen.set(key, count);
    if (count > 1) key = `${key}~${count}`;
    // A dated heading anywhere on the path (release notes group entries under a day) dates the entry.
    let date = null;
    for (const heading of section.path) date = date ?? parseDate(heading);
    const text = [section.path.join(". "), section.body].filter(Boolean).join("\n");
    if (section.body.length === 0 && section.path.length === 0) continue;
    entries.push({ key, title, url: "", date, text, empty: section.body.length === 0 });
  }
  return entries;
}

// Per-request or relative labels that must never reach a hash.
const VOLATILE_LINE = /^(updated|last updated|edited)\b.{0,40}\b(ago|yesterday|today|just now)\.?$/i;

/** Splits a Markdown page into one entry per heading, keyed by the path of headings above it. */
export function parseMarkdown(md) {
  const lines = [];
  let fenced = false;
  for (const raw of String(md).replace(/\r\n?/g, "\n").split("\n")) {
    if (/^\s{0,3}(```|~~~)/.test(raw)) {
      fenced = !fenced;
      continue;
    }
    const heading = fenced ? null : raw.match(/^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/);
    if (heading) {
      const text = markdownToText(heading[2]);
      if (text) lines.push({ level: heading[1].length, heading: text });
      continue;
    }
    const text = fenced ? squash(raw) : markdownToText(raw);
    if (text && !VOLATILE_LINE.test(text)) lines.push({ text });
  }
  return entriesFromSections(sectionsFromLines(lines));
}

function articleFragment(html) {
  // The article element when there is one (help pages), else main, else the body.
  for (const tag of ["article", "main", "body"]) {
    const found = [...html.matchAll(new RegExp(`<${tag}\\b[^>]*>([\\s\\S]*?)</${tag}\\s*>`, "gi"))].map((m) => m[1]);
    if (found.length > 0) return found.reduce((a, b) => (b.length > a.length ? b : a));
  }
  return html;
}

/** Splits the article part of an HTML page into one entry per heading. */
export function parseHtml(html) {
  let s = articleFragment(String(html));
  s = s.replace(/<!--[\s\S]*?-->/g, " ");
  s = s.replace(/<(script|style|svg|noscript|template|iframe|nav|button|form)\b[\s\S]*?<\/\1\s*>/gi, " ");
  const lines = [];
  let cursor = 0;
  const pushText = (fragment) => {
    for (const line of htmlToText(fragment).split("\n")) {
      const text = squash(line);
      if (text && !VOLATILE_LINE.test(text)) lines.push({ text });
    }
  };
  for (const m of s.matchAll(/<h([1-6])\b[^>]*>([\s\S]*?)<\/h\1\s*>/gi)) {
    pushText(s.slice(cursor, m.index));
    const heading = squash(htmlToText(m[2]).replace(/\n/g, " "));
    if (heading) lines.push({ level: Number(m[1]), heading });
    cursor = m.index + m[0].length;
  }
  pushText(s.slice(cursor));
  return entriesFromSections(sectionsFromLines(lines));
}

/** Lists the page addresses of a sitemap as entries (key and url are the address). */
export function parseSitemap(xml) {
  const entries = [];
  const seen = new Set();
  for (const m of String(xml).matchAll(/<loc(?:\s[^>]*)?>([\s\S]*?)<\/loc\s*>/gi)) {
    const url = squash(decodeEntities(stripCdata(m[1])));
    if (!/^https?:\/\//i.test(url) || seen.has(url)) continue;
    seen.add(url);
    let title = url;
    try {
      const u = new URL(url);
      title = decodeURIComponent(u.pathname).replace(/\/+$/, "") || u.hostname;
    } catch {
      // keep the raw address as the title
    }
    entries.push({ key: url, title, url, date: null, text: `${title} ${url}` });
  }
  return entries;
}

/** Parses `body` according to a source's `kind`. Unknown kinds give an empty list. */
export function parseSource(kind, body) {
  try {
    if (kind === "feed") return parseFeed(body);
    if (kind === "markdown") return parseMarkdown(body);
    if (kind === "html") return parseHtml(body);
    if (kind === "sitemap") return parseSitemap(body);
  } catch {
    return [];
  }
  return [];
}
