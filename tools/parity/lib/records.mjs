// Turns a new or changed entry into a feature record, and keeps the per-entry state.
//
// Invariants: a record never carries more of the upstream text than its title and one excerpt of
// fewer than 300 characters; the summary is written from a fixed vocabulary of this file's own
// words, never by copying sentences; ids are a pure function of (source id, entry key, content),
// so the same change always gets the same id and a changed entry gets a new one. The state keeps
// hashes only, never upstream text.

import { countMatches, excerpt, keywordRegExp, sha256, slug, squash } from "./text.mjs";

/** The id pattern every record id satisfies; workflows check it before using an id in a path. */
export const RECORD_ID = /^[a-z0-9][a-z0-9-]{2,119}$/;

// What a text seems to be about, said in our words. Order is the order used in summaries.
const TOPICS = [
  ["voice input", /\b(voice|speak|speech|spoken|microphone|dictat\w*)\b/i],
  ["typed input", /\b(typing|typed|type a|text box|text field)\b/i],
  ["keyboard shortcuts", /\b(shortcut|hotkey|key combination|esc|escape key)\b|(?:control|command|ctrl|cmd|option|alt)\s*\+/i],
  ["stopping or steering a running task", /\b(stop|stops|stopping|interrupt\w*|cancel\w*|pause\w*|steer\w*|take over|resume\w*)\b/i],
  ["pointer and keyboard actions", /\b(mouse|pointer|cursor|click\w*|scroll\w*|drag\w*|keystroke\w*)\b/i],
  ["settings", /\b(settings?|preferences?|configur\w*|toggle\w*)\b/i],
  ["speed", /\b(speed|faster|fastest|latency|real[- ]time|deliberate|balanced)\b/i],
  ["permissions", /\b(permissions?|accessibility|screen recording|consent|grant\w*)\b/i],
  ["safety checks or confirmations", /\b(safety|confirm\w*|review\w*|sensitive|approval|approve\w*|safeguards?)\b/i],
  ["memory or custom instructions", /\b(memory|memories|remember\w*|custom instructions?)\b/i],
  ["data handling", /\b(privacy|retention|retain\w*|stored|saved|transcripts?|recordings?)\b/i],
  ["Windows", /\bwindows\b/i],
  ["macOS", /\b(mac|macos|apple silicon)\b/i],
  ["availability or plans", /\b(availab\w*|roll\w* out|rollout|plans?|subscri\w*|regions?|countr\w*|waitlist)\b/i],
  ["apps, windows or files", /\b(apps?|applications?|browsers?|files?|folders?|tabs?|windows and|documents?)\b/i],
  ["the underlying model", /\b(models?|reasoning)\b/i],
  ["developer or API access", /\b(api|sdk|developers?|endpoint)\b/i],
];

/** Topics (in our own words) that a text touches, at most `max`. */
export function topicsOf(text, max = 6) {
  const found = [];
  for (const [label, pattern] of TOPICS) {
    if (pattern.test(text)) found.push(label);
    if (found.length >= max) break;
  }
  return found;
}

function sentencesOf(text) {
  return String(text)
    .split(/(?<=[.!?])\s+|\n+/)
    .map((s) => squash(s))
    .filter((s) => s.length > 0);
}

/** The state kept for one entry: a hash of its text and one short hash per sentence. */
export function fingerprint(entry) {
  const sentences = sentencesOf(entry.text).map((s) => sha256(s, 8));
  return { h: sha256(entry.text, 16), s: [...new Set(sentences)].sort().join(" ") };
}

/** The sentences of `entry` that the previous fingerprint did not contain. */
export function newSentences(entry, previous) {
  const known = new Set(previous && typeof previous.s === "string" ? previous.s.split(" ") : []);
  return sentencesOf(entry.text).filter((s) => !known.has(sha256(s, 8)));
}

function list(items) {
  if (items.length <= 1) return items.join("");
  return `${items.slice(0, -1).join(", ")} and ${items[items.length - 1]}`;
}

function tail(key) {
  const afterHash = key.includes("#") ? key.slice(key.lastIndexOf("#") + 1) : "";
  if (afterHash) return afterHash;
  const trimmed = key.replace(/[/?#]+$/, "");
  const last = trimmed.slice(trimmed.lastIndexOf("/") + 1);
  return last || trimmed;
}

/**
 * Builds the feature record for one entry.
 *
 * `change` is "new" or "updated"; `previous` is the stored fingerprint for an updated entry;
 * `detectedAt` is an ISO time from the injected clock.
 */
export function buildRecord({ source, entry, change, previous, keywords, detectedAt }) {
  const print = fingerprint(entry);
  const fresh = change === "updated" ? newSentences(entry, previous) : [];
  const focus = fresh.length > 0 ? fresh.join(" ") : entry.text;
  const mentions = countMatches(entry.text, keywords);
  const topics = topicsOf(focus);
  const where = source.name;
  const when = entry.date ? ` dated ${entry.date}` : "";

  const sentences = [];
  if (change === "new") {
    sentences.push(
      source.kind === "feed"
        ? `A new item${when} appeared in ${where}.`
        : source.kind === "sitemap"
          ? `A new page address appeared in ${where}.`
          : `A new section${when} appeared in ${where}.`,
    );
  } else {
    const count = fresh.length;
    sentences.push(
      count > 0
        ? `An existing ${source.kind === "feed" ? "item" : "section"}${when} in ${where} changed: ${count} sentence${count === 1 ? " is" : "s are"} new or reworded.`
        : `An existing ${source.kind === "feed" ? "item" : "section"}${when} in ${where} changed (text was removed or reordered).`,
    );
  }
  if (mentions > 0) {
    const words = [...new Set((entry.text.match(keywordRegExp(keywords)) ?? []).map((w) => w.toLowerCase()))];
    sentences.push(`It mentions ${list(words)} ${mentions} time${mentions === 1 ? "" : "s"}.`);
  }
  if (topics.length > 0) sentences.push(`It appears to be about ${list(topics)}.`);
  sentences.push("Read the source for the exact behaviour; the excerpt is a short quotation, not a specification.");

  const quote = excerpt(focus, keywords, 280);
  const id = `${source.id}--${slug(tail(entry.key), 44)}--${sha256(`${source.id}\n${entry.key}\n${print.h}`, 10)}`;

  return {
    schema: 1,
    id,
    title: squash(entry.title).slice(0, 200),
    date: entry.date ?? null,
    detected_at: detectedAt,
    change,
    source: source.id,
    source_name: source.name,
    source_url: entry.url || source.page || source.url,
    summary: sentences.join(" "),
    excerpt: quote,
    topics,
    content_hash: print.h,
  };
}
