// Text helpers for the parity watcher: entity decoding, tag stripping, slugs, hashes, dates
// and excerpts.
//
// Invariants: every function is pure and deterministic (no clock, no locale, no randomness),
// so the same page always gives the same keys, hashes and ids. Nothing here touches the network
// or the file system.

import { createHash } from "node:crypto";

const NAMED_ENTITIES = {
  amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " ", ndash: "-", mdash: "-",
  hellip: "...", lsquo: "'", rsquo: "'", ldquo: '"', rdquo: '"', copy: "(c)", reg: "(R)",
  trade: "(TM)", bull: "*", middot: "*", rarr: "->", larr: "<-", times: "x",
};

/** Decodes the HTML/XML entities that appear in feeds and help pages. Unknown names are kept. */
export function decodeEntities(input) {
  return String(input).replace(/&(#x[0-9a-f]+|#\d+|[a-z][a-z0-9]*);/gi, (whole, body) => {
    if (body[0] === "#") {
      const code = body[1] === "x" || body[1] === "X" ? parseInt(body.slice(2), 16) : parseInt(body.slice(1), 10);
      if (!Number.isFinite(code) || code <= 0 || code > 0x10ffff) return " ";
      try {
        return String.fromCodePoint(code);
      } catch {
        return " ";
      }
    }
    const named = NAMED_ENTITIES[body.toLowerCase()];
    return named === undefined ? whole : named;
  });
}

/** Folds typographic punctuation to ASCII and collapses all whitespace to single spaces. */
export function squash(input) {
  return String(input)
    .replace(/[\u2018\u2019\u201a\u2032]/g, "'")
    .replace(/[\u201c\u201d\u201e\u2033]/g, '"')
    .replace(/[\u2013\u2014\u2212]/g, "-")
    .replace(/\u2026/g, "...")
    .replace(/[\u00a0\u2000-\u200b\u202f\u205f\u3000\ufeff]/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

/** Removes CDATA wrappers, keeping their content. */
export function stripCdata(input) {
  return String(input).replace(/<!\[CDATA\[([\s\S]*?)\]\]>/g, "$1");
}

/**
 * Turns an HTML fragment into plain text: scripts, styles and comments are dropped, block
 * elements become line breaks, every other tag is removed, entities are decoded.
 */
export function htmlToText(html) {
  let s = String(html);
  s = s.replace(/<!--[\s\S]*?-->/g, " ");
  s = s.replace(/<(script|style|svg|noscript|template|iframe)\b[\s\S]*?<\/\1\s*>/gi, " ");
  s = s.replace(/<br\s*\/?>/gi, "\n");
  s = s.replace(/<\/(p|div|section|article|li|ul|ol|tr|table|h[1-6]|blockquote|pre|header|footer)\s*>/gi, "\n");
  s = s.replace(/<li\b[^>]*>/gi, "\n- ");
  s = s.replace(/<[^>]*>/g, " ");
  s = decodeEntities(s);
  return s
    .split("\n")
    .map((line) => squash(line))
    .filter((line) => line.length > 0)
    .join("\n");
}

/** Strips the Markdown syntax that would otherwise end up in an excerpt. */
export function markdownToText(md) {
  let s = String(md);
  s = s.replace(/```[\s\S]*?```/g, " ");
  s = s.replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1");
  s = s.replace(/\[([^\]]*)\]\([^)]*\)/g, "$1");
  s = s.replace(/<[^>]*>/g, " ");
  s = s.replace(/^\s{0,3}(#{1,6}|>|[-*+]|\d+\.)\s+/gm, "");
  s = s.replace(/[*_`~]{1,3}/g, "");
  return squash(decodeEntities(s));
}

/** A lowercase ASCII slug of at most `max` characters, safe as part of a file name. */
export function slug(input, max = 48) {
  const base = String(input)
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  const cut = base.slice(0, max).replace(/-+$/g, "");
  return cut.length > 0 ? cut : "x";
}

/** Hex SHA-256 of a string, cut to `length` characters. */
export function sha256(input, length = 64) {
  return createHash("sha256").update(String(input), "utf8").digest("hex").slice(0, length);
}

const MONTHS = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

function isoDate(year, month, day) {
  const y = Number(year);
  const m = Number(month);
  const d = Number(day);
  if (!(y >= 1990 && y <= 2200 && m >= 1 && m <= 12 && d >= 1 && d <= 31)) return null;
  return `${String(y).padStart(4, "0")}-${String(m).padStart(2, "0")}-${String(d).padStart(2, "0")}`;
}

/**
 * Finds the first calendar date in a string and returns it as YYYY-MM-DD, or null.
 * Understands ISO dates, feed dates ("Mon, 14 Dec 2026 18:00:00 GMT") and written dates
 * ("December 14, 2026", "Jul 9, 2026", "November 26 2024"). The date is taken as written;
 * no time-zone conversion is done, so the result never depends on where the watcher runs.
 */
export function parseDate(input) {
  if (input === undefined || input === null) return null;
  const s = String(input);
  let m = s.match(/(?<!\d)(\d{4})-(\d{2})-(\d{2})(?!\d)/);
  if (m) return isoDate(m[1], m[2], m[3]);
  m = s.match(/\b(\d{1,2})\s+([A-Za-z]{3})[a-z]*\.?,?\s+(\d{4})\b/);
  if (m) {
    const month = MONTHS.indexOf(m[2].toLowerCase());
    if (month >= 0) return isoDate(m[3], month + 1, m[1]);
  }
  m = s.match(/\b([A-Za-z]{3})[a-z]*\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(\d{4})\b/);
  if (m) {
    const month = MONTHS.indexOf(m[1].toLowerCase());
    if (month >= 0) return isoDate(m[3], month + 1, m[2]);
  }
  return null;
}

function escapeRegExp(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** One case-insensitive expression that matches any of the keywords. */
export function keywordRegExp(keywords) {
  const parts = keywords.map((k) => escapeRegExp(String(k).trim())).filter((k) => k.length > 0);
  if (parts.length === 0) return /(?!)/g;
  return new RegExp(`(?:${parts.join("|")})`, "gi");
}

/** How many times any keyword occurs in the text. */
export function countMatches(text, keywords) {
  const found = String(text).match(keywordRegExp(keywords));
  return found ? found.length : 0;
}

/**
 * A short quotation of at most `max` characters around the first keyword (or from the start
 * when there is none), cut at word boundaries and marked with "..." where text was left out.
 */
export function excerpt(text, keywords, max = 280) {
  const flat = squash(text);
  if (flat.length <= max) return flat;
  const budget = max - 6;
  const at = flat.search(keywordRegExp(keywords));
  let start = at < 0 ? 0 : Math.max(0, at - Math.floor(budget / 3));
  if (start + budget > flat.length) start = Math.max(0, flat.length - budget);
  let end = Math.min(flat.length, start + budget);
  if (start > 0) {
    const space = flat.indexOf(" ", start);
    if (space >= 0 && space < start + 40) start = space + 1;
  }
  if (end < flat.length) {
    const space = flat.lastIndexOf(" ", end);
    if (space > start + 40) end = space;
  }
  const body = flat.slice(start, end).trim();
  return `${start > 0 ? "..." : ""}${body}${end < flat.length ? "..." : ""}`;
}
