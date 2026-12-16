// A stand-in for the OpenDive apps server, for tests only. It serves the routes of the mini app
// contract from the files in ../web, so the page can be tried without the Rust side.
//
// Invariants:
// - Listens on 127.0.0.1 only.
// - Every response carries the Content-Security-Policy of the contract (or the stricter one
//   when asked), so the page is always tested under it.
// - Vendor files come from the pinned URLs in ../web/vendor.json, once, and then from a disk
//   cache outside the repository.
// - Posts to /od/api/ are kept in memory and can be read back at /__test/posts.

import http from "node:http";
import fs from "node:fs";
import fsp from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const WEB = path.join(HERE, "..", "web");

/** The policy the contract puts on every HTML response. */
export const CSP_CONTRACT =
  "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' blob:; worker-src 'self' blob:; " +
  "connect-src 'self'; img-src 'self' data: blob:; media-src 'self' data: blob:; " +
  "style-src 'self' 'unsafe-inline'; font-src 'self'; frame-ancestors 'none'; base-uri 'none'; " +
  "form-action 'none'";

/**
 * The contract policy plus a sandbox with no popups. With the "strict" option the server also
 * puts the policy on every response and refuses to hand out service worker scripts. The leak
 * probe in e2e.mjs shows what each of the three closes.
 */
export const CSP_STRICT = CSP_CONTRACT + "; sandbox allow-scripts allow-same-origin";

/** Where throwaway files go. Tests set OD_TEST_DIR; the default is the system temp folder. */
export function testDir() {
  return process.env.OD_TEST_DIR || path.join(os.tmpdir(), "opendive-apps-webtest");
}

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".wasm": "application/wasm",
  ".map": "application/json",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".png": "image/png",
  ".mp4": "video/mp4",
  ".webm": "video/webm",
  ".mp3": "audio/mpeg",
  ".wav": "audio/wav",
  ".ogg": "audio/ogg",
};

const NAME = /^[a-z0-9][a-z0-9-]{1,39}$/;
const SAFE_PATH = /^[A-Za-z0-9._-]+(\/[A-Za-z0-9._-]+)*$/;

function typeOf(file) {
  return TYPES[path.extname(file).toLowerCase()] || "application/octet-stream";
}

/** Reads the three header comment lines of a mini app, the way the maker reads them back. */
export function readHeader(source) {
  const out = { name: "", about: "", needs: [] };
  for (const line of source.split("\n").slice(0, 12)) {
    const m = /^\/\/\s*(name|about|needs):\s*(.*)$/.exec(line.trim());
    if (!m) continue;
    if (m[1] === "needs") out.needs = m[2].split(/[\s,]+/).filter(Boolean);
    else out[m[1]] = m[2].trim();
  }
  return out;
}

/**
 * Starts the server.
 * options: port (0 picks a free one), appsDir (extra apps, <appsDir>/<name>/app.js),
 * mediaDir (served at /__test/media/), cacheDir (vendor cache), key, allowed (names that may
 * call od.run), csp ("contract" or "strict"), cspOn ("all" or "html", default "all" when
 * strict), refuseServiceWorkers (default true when strict).
 */
export async function startDevServer(options = {}) {
  const key = options.key || "test-key";
  const cacheDir = options.cacheDir || path.join(testDir(), "vendor-cache");
  const appsDir = options.appsDir || path.join(testDir(), "apps");
  const mediaDir = options.mediaDir || path.join(testDir(), "media");
  const allowed = new Set(options.allowed || []);
  const strict = (options.csp || process.env.OD_CSP) === "strict";
  const csp = strict ? CSP_STRICT : CSP_CONTRACT;
  const cspOn = options.cspOn || (strict ? "all" : "html");
  const refuseServiceWorkers = options.refuseServiceWorkers === undefined ? strict : options.refuseServiceWorkers;
  const vendor = JSON.parse(await fsp.readFile(path.join(WEB, "vendor.json"), "utf8"));
  const posts = [];
  const requests = [];
  const inflight = new Map();

  function send(res, status, type, body, extra = {}) {
    const headers = { "Content-Type": type, "Cache-Control": "no-store", ...extra };
    if (cspOn === "all" || type.startsWith("text/html")) headers["Content-Security-Policy"] = csp;
    res.writeHead(status, headers);
    res.end(body);
  }
  const json = (res, status, value) => send(res, status, TYPES[".json"], JSON.stringify(value));
  const notFound = (res) => send(res, 404, "text/plain", "not found");

  async function sendFile(res, file, extra) {
    try {
      const body = await fsp.readFile(file);
      send(res, 200, typeOf(file), body, extra);
    } catch {
      notFound(res);
    }
  }

  /** Fetches a vendor file once, then serves it from the cache. */
  async function cached(res, url, file) {
    try {
      if (!fs.existsSync(file)) {
        if (!inflight.has(file)) inflight.set(file, download(url, file).finally(() => inflight.delete(file)));
        await inflight.get(file);
      }
      // The pinned files never change, so the browser may keep them.
      const body = await fsp.readFile(file);
      send(res, 200, typeOf(file), body, { "Cache-Control": "public, max-age=31536000, immutable" });
    } catch (err) {
      send(res, 502, "text/plain", "vendor fetch failed: " + err.message);
    }
  }

  async function download(url, file) {
    const r = await fetch(url);
    if (!r.ok) throw new Error(url + " answered " + r.status);
    await fsp.mkdir(path.dirname(file), { recursive: true });
    const tmp = file + ".part";
    await fsp.writeFile(tmp, Buffer.from(await r.arrayBuffer()));
    await fsp.rename(tmp, file);
  }

  /** An app is either an example (web/examples/<name>.js) or a folder under appsDir. */
  function appSource(name) {
    const folder = path.join(appsDir, name, "app.js");
    if (fs.existsSync(folder)) return folder;
    const example = path.join(WEB, "examples", name + ".js");
    return fs.existsSync(example) ? example : null;
  }

  async function appJson(name) {
    const file = path.join(appsDir, name, "app.json");
    if (fs.existsSync(file)) return JSON.parse(await fsp.readFile(file, "utf8"));
    const src = appSource(name);
    if (!src) return null;
    const head = readHeader(await fsp.readFile(src, "utf8"));
    return {
      name,
      about: head.about,
      request: "",
      needs: head.needs,
      allowed: allowed.has(name) ? ["computer"] : [],
      created_ms: 0,
      version: 1,
    };
  }

  function readBody(req) {
    return new Promise((resolve) => {
      let text = "";
      req.on("data", (d) => (text += d));
      req.on("end", () => {
        try {
          resolve(JSON.parse(text || "{}"));
        } catch {
          resolve(null);
        }
      });
    });
  }

  async function api(req, res, url) {
    if (req.headers["x-opendive-key"] !== key) return json(res, 401, { ok: false, why: "bad key" });
    const route = url.pathname.slice("/od/api/".length);
    if (req.method === "GET" && route === "app") {
      const name = url.searchParams.get("name") || "";
      const info = NAME.test(name) ? await appJson(name) : null;
      return info ? json(res, 200, info) : json(res, 404, { ok: false, why: "no such app" });
    }
    if (req.method !== "POST") return notFound(res);
    const body = await readBody(req);
    if (!body) return json(res, 400, { ok: false, why: "bad json" });
    posts.push({ t: Date.now(), path: url.pathname, body });
    if (route === "run") {
      if (!allowed.has(body.app)) {
        return json(res, 403, { ok: false, why: "This mini app is not allowed to use the computer." });
      }
      return json(res, 200, { ok: true, summary: "test server: would carry out: " + body.task });
    }
    if (route === "state" || route === "log") return json(res, 200, { ok: true });
    return notFound(res);
  }

  async function handle(req, res) {
    const url = new URL(req.url, "http://127.0.0.1");
    const p = url.pathname;
    requests.push({ t: Date.now(), method: req.method, path: p, sw: req.headers["service-worker"] || "" });

    // A service worker could answer for the page with no policy at all, so it gets no script.
    if (refuseServiceWorkers && req.headers["service-worker"]) return send(res, 403, "text/plain", "no service workers");

    if (p.startsWith("/od/api/")) return api(req, res, url);
    if (p === "/__test/posts") return json(res, 200, { posts });
    if (p === "/__test/requests") return json(res, 200, { requests });
    if (p === "/__test/reset") {
      posts.length = 0;
      requests.length = 0;
      return json(res, 200, { ok: true });
    }
    if (p.startsWith("/__test/media/")) {
      const rel = p.slice("/__test/media/".length);
      return SAFE_PATH.test(rel) ? sendFile(res, path.join(mediaDir, rel)) : notFound(res);
    }
    if (req.method !== "GET") return notFound(res);

    if (p === "/od/sdk.js") return sendFile(res, path.join(WEB, "sdk.js"));
    if (p === "/od/tick.js") return sendFile(res, path.join(WEB, "tick.js"));
    if (p === "/od/vendor.json") return sendFile(res, path.join(WEB, "vendor.json"));

    if (p.startsWith("/od/vendor/models/")) {
      const file = p.slice("/od/vendor/models/".length);
      const from = vendor.models[file];
      return from ? cached(res, from, path.join(cacheDir, "models", file)) : notFound(res);
    }
    if (p.startsWith("/od/vendor/")) {
      const rest = p.slice("/od/vendor/".length);
      const cut = rest.indexOf("/");
      const pkg = vendor.packages[rest.slice(0, cut)];
      const rel = rest.slice(cut + 1);
      if (cut < 1 || !pkg || !SAFE_PATH.test(rel)) return notFound(res);
      const from = "https://cdn.jsdelivr.net/npm/" + pkg.npm + "@" + pkg.version + "/" + rel;
      return cached(res, from, path.join(cacheDir, rest.slice(0, cut) + "@" + pkg.version, rel));
    }

    const m = /^\/a\/([^/]+)\/(.*)$/.exec(p);
    if (m && NAME.test(m[1])) {
      const [, name, rest] = m;
      const src = appSource(name);
      if (!src) return notFound(res);
      if (rest === "") return sendFile(res, path.join(WEB, "shell.html"));
      if (rest === "app.js") return sendFile(res, src);
      if (rest.startsWith("files/") && SAFE_PATH.test(rest)) {
        return sendFile(res, path.join(appsDir, name, rest));
      }
    }
    return notFound(res);
  }

  const server = http.createServer((req, res) => {
    handle(req, res).catch((err) => send(res, 500, "text/plain", String(err)));
  });
  await new Promise((resolve) => server.listen(options.port || 0, "127.0.0.1", resolve));
  const port = server.address().port;

  return {
    port,
    key,
    url: "http://127.0.0.1:" + port,
    posts,
    requests,
    appsDir,
    mediaDir,
    cacheDir,
    /** The address of an app's page, with the key the way the real opener passes it. */
    appUrl(name, params = {}) {
      const q = new URLSearchParams({ k: key, ...params });
      return "http://127.0.0.1:" + port + "/a/" + name + "/?" + q;
    },
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

// Run directly: node devserver.mjs [port]
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const port = Number(process.argv[2] || process.env.PORT || 47800);
  const server = await startDevServer({ port });
  console.log("dev server on " + server.url);
  console.log("try " + server.appUrl("focus"));
  console.log("vendor cache in " + server.cacheDir);
}
