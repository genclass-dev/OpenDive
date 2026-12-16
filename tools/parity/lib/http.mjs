// The polite HTTP client of the parity watcher.
//
// Invariants: one GET per source per run (plus one robots.txt read per host, cached for the run);
// robots.txt Disallow is honoured for every address on the way, redirects included; requests to
// one host are spaced by its Crawl-delay (at least `minDelayMs`); a conditional request is sent
// when the last run stored an ETag or Last-Modified; every failure is returned as a value
// ({ status: "error" | "disallowed" }), nothing is thrown at the caller; no cookies, no
// credentials, no JavaScript.

import { checkRobots, parseRobots } from "./robots.mjs";

const MAX_REDIRECTS = 5;
const MAX_CRAWL_DELAY_MS = 30_000;

async function readCapped(response, maxBytes) {
  if (!response.body) return "";
  const reader = response.body.getReader();
  const chunks = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > maxBytes) {
      try {
        await reader.cancel();
      } catch {
        // already closed
      }
      throw new Error(`response is larger than ${maxBytes} bytes`);
    }
    chunks.push(value);
  }
  return new TextDecoder("utf-8").decode(Buffer.concat(chunks));
}

function reasonOf(error) {
  if (error && typeof error === "object") {
    if (error.name === "TimeoutError" || error.name === "AbortError") return "timed out";
    const cause = error.cause && typeof error.cause === "object" ? error.cause.code || error.cause.message : "";
    return [error.message, cause].filter(Boolean).join(": ") || "request failed";
  }
  return String(error);
}

/**
 * Creates the client.
 *
 * `fetchImpl` is the fetch function to use (tests pass a fake), `userAgent` the full header value,
 * `token` the product token matched against robots.txt groups, `sleep(ms)` the wait function.
 */
export function createClient({
  fetchImpl = globalThis.fetch,
  userAgent,
  token,
  sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  timeoutMs = 30_000,
  maxBytes = 16 * 1024 * 1024,
  minDelayMs = 1_000,
}) {
  const robots = new Map(); // origin -> { groups } | { unavailable: reason }
  const contacted = new Map(); // origin -> delay in ms before its next request
  let requests = 0;

  async function raw(url, headers) {
    const origin = new URL(url).origin;
    if (contacted.has(origin)) await sleep(contacted.get(origin));
    else contacted.set(origin, minDelayMs);
    requests += 1;
    return fetchImpl(url, {
      method: "GET",
      redirect: "manual",
      headers: { "user-agent": userAgent, ...headers },
      signal: AbortSignal.timeout(timeoutMs),
    });
  }

  async function robotsFor(origin) {
    if (robots.has(origin)) return robots.get(origin);
    let entry;
    try {
      let url = `${origin}/robots.txt`;
      let response = await raw(url, { accept: "text/plain,*/*;q=0.5" });
      // Follow a redirect of robots.txt itself, but only within the same host.
      for (let hop = 0; hop < 2 && response.status >= 300 && response.status < 400; hop += 1) {
        const next = new URL(response.headers.get("location") ?? "", url);
        if (next.origin !== origin) break;
        url = next.href;
        response = await raw(url, { accept: "text/plain,*/*;q=0.5" });
      }
      if (response.status >= 200 && response.status < 300) {
        entry = { groups: parseRobots(await readCapped(response, 512 * 1024)) };
      } else if (response.status >= 500) {
        entry = { unavailable: `robots.txt answered ${response.status}` };
      } else {
        // 3xx elsewhere or 4xx: no usable rules, which RFC 9309 treats as "no restrictions".
        entry = { groups: [] };
      }
    } catch (error) {
      entry = { unavailable: `robots.txt could not be read (${reasonOf(error)})` };
    }
    robots.set(origin, entry);
    return entry;
  }

  async function allowed(url) {
    const u = new URL(url);
    if (u.protocol !== "https:" && u.protocol !== "http:") return { ok: false, reason: `unsupported scheme ${u.protocol}` };
    const entry = await robotsFor(u.origin);
    if (entry.unavailable) return { ok: false, reason: entry.unavailable };
    const verdict = checkRobots(entry.groups, token, `${u.pathname}${u.search}`);
    if (verdict.crawlDelay !== null) {
      const wait = Math.min(MAX_CRAWL_DELAY_MS, Math.max(minDelayMs, Math.round(verdict.crawlDelay * 1000)));
      contacted.set(u.origin, wait);
    }
    return verdict.allowed ? { ok: true } : { ok: false, reason: `robots.txt disallows ${u.pathname}` };
  }

  /**
   * Fetches one address. `validators` may carry { etag, lastModified } from the previous run.
   * Resolves to one of:
   *   { status: "ok", body, etag, lastModified, finalUrl }
   *   { status: "not-modified" }
   *   { status: "disallowed", reason }
   *   { status: "error", reason }
   */
  async function get(url, validators = {}) {
    try {
      let current = new URL(url).href;
      for (let hop = 0; hop <= MAX_REDIRECTS; hop += 1) {
        const permit = await allowed(current);
        if (!permit.ok) return { status: "disallowed", reason: permit.reason };
        const headers = { accept: "application/rss+xml,application/atom+xml,application/xml,text/markdown,text/html;q=0.9,*/*;q=0.5" };
        // Validators belong to the address they were stored for, so only the first hop sends them.
        if (hop === 0 && validators.etag) headers["if-none-match"] = validators.etag;
        if (hop === 0 && validators.lastModified) headers["if-modified-since"] = validators.lastModified;
        const response = await raw(current, headers);
        if (response.status === 304) return { status: "not-modified" };
        if (response.status >= 300 && response.status < 400) {
          const location = response.headers.get("location");
          if (!location) return { status: "error", reason: `HTTP ${response.status} without a Location header` };
          current = new URL(location, current).href;
          continue;
        }
        if (response.status < 200 || response.status >= 300) return { status: "error", reason: `HTTP ${response.status}` };
        const body = await readCapped(response, maxBytes);
        return {
          status: "ok",
          body,
          etag: hop === 0 ? response.headers.get("etag") : null,
          lastModified: hop === 0 ? response.headers.get("last-modified") : null,
          finalUrl: current,
        };
      }
      return { status: "error", reason: `more than ${MAX_REDIRECTS} redirects` };
    } catch (error) {
      return { status: "error", reason: reasonOf(error) };
    }
  }

  return { get, requestCount: () => requests };
}
