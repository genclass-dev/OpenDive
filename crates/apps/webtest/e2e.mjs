// End to end tests for the web side of mini apps: the real page, the real MediaPipe, a fake
// camera, in headless Chromium, under the Content-Security-Policy of the contract.
//
//   node crates/apps/webtest/e2e.mjs            runs every part
//   node crates/apps/webtest/e2e.mjs focus      runs the named parts only
//
// Parts: focus, fingers, phone, errors, docs, background, timing, leaks.
//
// Invariants:
// - Never opens a real camera or microphone: Chromium gets a fake camera fed from a file.
// - Never makes a sound: the browser is muted and the system voice is replaced by a recorder,
//   because headless Chromium on a Mac would otherwise speak through the real speakers.
// - Never touches a browser the person uses: only Playwright's cached Chromium build 1255,
//   headless, one at a time, closed when the part ends.
// - Test media is built under the test folder (OD_TEST_DIR, default the system temp folder),
//   never in the repository. The sample photos are MediaPipe's own public ones.
// - Says what is missing instead of failing in a confusing way.

import fs from "node:fs";
import fsp from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import dgram from "node:dgram";
import { spawn, execFileSync } from "node:child_process";

import { startDevServer, testDir } from "./devserver.mjs";

const DIR = testDir();
const MEDIA = path.join(DIR, "media");
const APPS = path.join(DIR, "apps");
const SAMPLES = "https://storage.googleapis.com/mediapipe-assets/";
const BUILD = "1255";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---- the report

let failed = 0;
function check(name, ok, detail = "") {
  if (!ok) failed += 1;
  console.log((ok ? "ok    " : "FAIL  ") + name + (detail ? "  [" + detail + "]" : ""));
}
function note(text) {
  console.log("note  " + text);
}
function title(text) {
  console.log("\n== " + text);
}

// ---- what the tests need on disk

function browserPath(kind) {
  const base = process.env.PLAYWRIGHT_BROWSERS_PATH || path.join(os.homedir(), "Library", "Caches", "ms-playwright");
  const file =
    kind === "shell"
      ? path.join(base, "chromium_headless_shell-" + BUILD, "chrome-headless-shell-mac-arm64", "chrome-headless-shell")
      : path.join(base, "chromium-" + BUILD, "chrome-mac-arm64", "Google Chrome for Testing.app", "Contents", "MacOS", "Google Chrome for Testing");
  return fs.existsSync(file) ? file : null;
}

async function ensureMedia() {
  await fsp.mkdir(MEDIA, { recursive: true });
  const photos = ["portrait.jpg", "thumb_up.jpg", "victory.jpg", "fist.jpg", "right_hands.jpg", "cats_and_dogs.jpg"];
  for (const name of photos) {
    const file = path.join(MEDIA, name);
    if (fs.existsSync(file)) continue;
    const res = await fetch(SAMPLES + name);
    if (!res.ok) throw new Error("could not fetch the sample photo " + name + " (" + res.status + ")");
    await fsp.writeFile(file, Buffer.from(await res.arrayBuffer()));
  }
  const ff = (args) => execFileSync("ffmpeg", ["-v", "error", "-y", ...args]);
  try {
    execFileSync("ffmpeg", ["-version"], { stdio: "ignore" });
  } catch {
    throw new Error("ffmpeg is missing. It builds the fake camera video. Install it and run again.");
  }
  // The head and shoulders of the sample portrait, in the shape of a camera picture.
  const face = path.join(MEDIA, "face.jpg");
  if (!fs.existsSync(face)) ff(["-i", path.join(MEDIA, "portrait.jpg"), "-vf", "crop=640:480:90:0", face]);
  // The fake camera: the face for 6 seconds, nothing for 9, the face for 6. Chromium loops it.
  const video = path.join(MEDIA, "face-gone-face.y4m");
  if (!fs.existsSync(video)) {
    ff([
      "-loop", "1", "-t", "6", "-i", face,
      "-f", "lavfi", "-t", "9", "-i", "color=black:s=640x480:r=5",
      "-loop", "1", "-t", "6", "-i", face,
      "-filter_complex", "[0:v]fps=5,format=yuv420p[a];[1:v]fps=5,format=yuv420p[b];[2:v]fps=5,format=yuv420p[c];[a][b][c]concat=n=3:v=1:a=0",
      "-pix_fmt", "yuv420p", video,
    ]);
  }
  return { video, cycle: { face: 6, gone: 9, total: 21 } };
}

/** Small apps the tests need that are not examples. Written under the test folder. */
async function writeTestApps() {
  const apps = {
    "bad-syntax": '// name: bad-syntax\n// about: Does not parse\n// needs: sound\nexport default async function (od) {\n  od.log("hi"\n}\n',
    "bad-throw": "// name: bad-throw\n// about: Throws in a timer\n// needs: sound\nexport default async function (od) {\n  od.every(200, () => {\n    const nothing = null;\n    nothing.field = 1;\n  });\n}\n",
    "bad-main": '// name: bad-main\n// about: Throws at once\n// needs: sound\nexport default async function (od) {\n  await od.sleep(50);\n  throw new Error("the plan fell over");\n}\n',
    "no-default": "// name: no-default\n// about: Has no default export\n// needs: sound\nexport const nothing = 1;\n",
    "no-need": "// name: no-need\n// about: Uses the camera without saying so\n// needs: sound\nexport default async function (od) {\n  od.watch.face(() => {});\n}\n",
    runner: '// name: runner\n// about: Asks OpenDive to do a task\n// needs: computer\nexport default async function (od) {\n  const out = await od.run("open the calculator");\n  od.log("RESULT " + JSON.stringify(out));\n}\n',
    "runner-no": '// name: runner-no\n// about: Asks OpenDive to do a task without leave\n// needs: computer\nexport default async function (od) {\n  const out = await od.run("open the calculator");\n  od.log("RESULT " + JSON.stringify(out));\n}\n',
    "spot-dog":
      '// name: spot-dog\n// about: The phone example, looking for a dog\n// needs: camera sound\nexport default async function (od) {\n  const objects = od.watch.objects({ labels: ["dog"], minScore: 0.4 });\n  od.when(() => objects.state !== null && objects.state.has("dog"), { for: 1000, repeat: 10000, gap: 10000 }, () => {\n    od.show("Dog in view");\n    od.play("chime");\n    od.say("There is a dog");\n  });\n}\n',
    sounds:
      '// name: sounds\n// about: Plays each kind of sound and saves a value\n// needs: sound notify\nexport default async function (od) {\n  od.play("beep");\n  od.play("files/missing.mp3");\n  od.play("nonsense");\n  od.notify("Title", "Body");\n  od.store.set("count", (od.store.get("count") || 0) + 1);\n  od.log("count", od.store.get("count"));\n  let n = 0;\n  od.after(300, () => od.log("after fired"));\n  const t = od.every(100, () => { n += 1; if (n === 3) { t.stop(); od.log("every stopped at", n); } });\n  od.onStop(() => od.log("cleaned up"));\n}\n',
    mic:
      '// name: mic\n// about: Reads how loud the microphone is\n// needs: microphone\nexport default async function (od) {\n  let top = 0;\n  let n = 0;\n  od.watch.sound((s) => {\n    n += 1;\n    if (s.level > top) top = s.level;\n  });\n  // The audio device can take a few seconds to open the first time.\n  while (n < 20) await od.sleep(200);\n  od.log("MIC " + JSON.stringify({ top, n }));\n}\n',
    ticks:
      "// name: ticks\n// about: Counts timer ticks, to measure pace\n// needs: camera\nexport default async function (od) {\n  window.ticks = { every100: 0, every250: 0, plain100: 0, sleeps: 0 };\n  od.every(100, () => window.ticks.every100++);\n  od.every(250, () => window.ticks.every250++);\n  setInterval(() => window.ticks.plain100++, 100);\n  od.watch.face(() => {});\n  while (true) {\n    await od.sleep(500);\n    window.ticks.sleeps++;\n  }\n}\n",
  };
  for (const [name, source] of Object.entries(apps)) {
    await fsp.mkdir(path.join(APPS, name), { recursive: true });
    await fsp.writeFile(path.join(APPS, name, "app.js"), source);
  }
}

// ---- driving the browser with Playwright

let playwright = null;
async function loadPlaywright() {
  if (playwright) return playwright;
  try {
    playwright = await import("playwright-core");
  } catch {
    throw new Error("playwright-core is missing. Run: npm install --prefix crates/apps/webtest");
  }
  return playwright;
}

/** Headless Chromium with a fake camera. On a Mac it is told to use the real GPU. */
async function launch(media, extra = []) {
  const { chromium } = await loadPlaywright();
  const executablePath = browserPath("shell");
  if (!executablePath) throw new Error("Playwright's headless Chromium build " + BUILD + " is not in the cache.");
  const args = [
    "--use-fake-ui-for-media-stream",
    "--use-fake-device-for-media-stream",
    "--use-file-for-fake-video-capture=" + media.video,
    "--autoplay-policy=no-user-gesture-required",
    "--mute-audio",
    ...(process.platform === "darwin" ? ["--use-angle=metal"] : []),
    ...extra,
  ];
  return chromium.launch({ executablePath, headless: true, args });
}

/**
 * Runs in the page before anything else. Records policy violations, and stands in for the
 * system voice: it records what the page asked it to say and says nothing out loud.
 */
function pageProbe() {
  window.__csp = [];
  document.addEventListener("securitypolicyviolation", (e) => window.__csp.push({ directive: e.effectiveDirective, uri: e.blockedURI }));
  window.__spoken = [];
  const synth = window.speechSynthesis;
  if (synth) {
    synth.speak = (u) => {
      window.__spoken.push({ t: performance.now(), text: u.text });
      // A real voice takes a moment and then reports the end.
      setTimeout(() => u.dispatchEvent(new Event("end")), 400);
    };
    synth.cancel = () => {
      window.__spoken.push({ t: performance.now(), cancel: true });
    };
  }
}

/** A fresh context whose pages can reach the test server and nothing else. */
async function newContext(browser, server) {
  const context = await browser.newContext();
  const outside = [];
  await context.addInitScript(pageProbe);
  await context.route("**/*", (route) => {
    const url = route.request().url();
    if (url.startsWith(server.url + "/") || url.startsWith("blob:") || url.startsWith("data:")) return route.continue();
    outside.push(url);
    return route.abort();
  });
  return { context, outside };
}

async function openApp(context, server, name, params = {}) {
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  await page.goto(server.appUrl(name, params));
  return { page, errors };
}

const shellState = (page) => page.evaluate(() => (window.odShell ? { state: odShell.state, detail: odShell.detail } : { state: "none", detail: "" }));

async function waitFor(fn, ms = 15000, step = 150) {
  const end = Date.now() + ms;
  for (;;) {
    const value = await fn();
    if (value) return value;
    if (Date.now() > end) return null;
    await sleep(step);
  }
}

const logs = (server, app) => server.posts.filter((p) => p.path.endsWith("/log") && p.body.app === app).map((p) => p.body.text);
const states = (server, app) => server.posts.filter((p) => p.path.endsWith("/state") && p.body.app === app).map((p) => p.body.state);

// ---- part: focus

async function partFocus(media) {
  title("focus: the fake camera shows a face, then nothing, then the face, under the contract's policy");
  const server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA });
  const browser = await launch(media);
  try {
    const { context, outside } = await newContext(browser, server);
    const { page, errors } = await openApp(context, server, "focus", { autostart: "1" });
    const renderer = await page.evaluate(() => {
      const gl = document.createElement("canvas").getContext("webgl2");
      const ext = gl && gl.getExtension("WEBGL_debug_renderer_info");
      return ext ? gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) : "none";
    });
    note("browser " + browser.version() + ", graphics: " + renderer);
    check("the key is taken out of the address bar", !page.url().includes("k="), page.url().replace(server.url, ""));

    // Watch two full turns of the fake camera.
    const samples = [];
    const end = Date.now() + (media.cycle.total * 2 + 4) * 1000;
    while (Date.now() < end) {
      samples.push(await page.evaluate(() => ({ t: performance.now(), face: odShell.latest().face || null, state: odShell.state })));
      await sleep(200);
    }
    const spoken = await page.evaluate(() => window.__spoken);
    const stats = await page.evaluate(() => odShell.stats().face);
    const seen = samples.filter((s) => s.face);
    const says = spoken.filter((s) => s.text).map((s) => s.t);
    const cancels = spoken.filter((s) => s.cancel).map((s) => s.t);

    // Split the timeline into stretches with and without a face.
    const spans = [];
    for (const s of seen) {
      const last = spans[spans.length - 1];
      if (last && last.present === s.face.present) last.to = s.t;
      else spans.push({ present: s.face.present, from: s.t, to: s.t });
    }
    const here = spans.filter((s) => s.present && s.to - s.from > 2000);
    const gone = spans.filter((s) => !s.present && s.to - s.from > 5000);
    const shape = spans.map((s) => (s.present ? "face " : "gone ") + ((s.to - s.from) / 1000).toFixed(1) + "s").join(", ");

    const seenStates = [...new Set(samples.map((s) => s.state))];
    check("the app reached running and never failed", samples[samples.length - 1].state === "running" && !seenStates.includes("error") && errors.length === 0, seenStates.join(",") + " " + errors.join("; "));
    check("the face is seen, lost and seen again", here.length >= 2 && gone.length >= 2, shape);
    const whileHere = seen.filter((s) => s.face.present);
    const calm = whileHere.filter((s) => !s.face.away && !s.face.down);
    check("while the face is shown: present, not away, not down", whileHere.length > 20 && calm.length === whileHere.length, calm.length + " of " + whileHere.length + " samples");
    const sway = whileHere.reduce((m, s) => Math.max(m, Math.abs(s.face.yaw), Math.abs(s.face.pitch)), 0);
    note("largest yaw or pitch read on the still face, from its resting pose: " + sway + " degrees");

    // Each stretch without a face: the first "Do your work" comes after the hold time.
    let firstOk = gone.length > 0;
    const delays = [];
    for (const g of gone) {
      const inSpan = says.filter((t) => t >= g.from - 500 && t <= g.to + 300);
      const delay = inSpan.length ? inSpan[0] - g.from : NaN;
      delays.push(Math.round(delay) + " ms, " + inSpan.length + " times");
      // The sample that first shows the face gone is up to one sample and one detection late.
      if (!(delay >= 1500 - 500 && delay <= 1500 + 400)) firstOk = false;
      if (inSpan.length !== 2) firstOk = false;
    }
    check('says "Do your work" once the face has been gone for 1.5 s, twice in 9 s', firstOk, delays.join(" | "));
    const texts = spoken.filter((s) => s.text).map((s) => s.text);
    check("the words given to the system voice are exactly: Do your work", texts.length > 0 && texts.every((t) => t === "Do your work"), texts.length + " calls");
    const gaps = says.slice(1).map((t, i) => Math.round(t - says[i]));
    // The rule reads its clock at the start of a tick and the call to the voice lands a
    // millisecond or two later, so two calls can measure a hair under the limit.
    check("never repeats faster than every 6 s (to within 20 ms, measured at the voice)", gaps.length > 0 && gaps.every((g) => g >= 5980), "gaps ms: " + gaps.join(", "));
    const idle = says.filter((t) => here.some((h) => t > h.from + 600 && t < h.to));
    check("says nothing while the face is shown", idle.length === 0, idle.length + " calls");
    const quieted = gone.filter((g) => cancels.some((t) => t >= g.to - 300 && t <= g.to + 900));
    check("goes quiet when the face is back", quieted.length === gone.length, quieted.length + " of " + gone.length + " returns");

    const lines = logs(server, "focus");
    check("each call is also posted to the host log", lines.filter((l) => l === "say: Do your work").length === says.length && lines.includes("silence"), lines.filter((l) => l.startsWith("say")).length + " say lines");
    check("states posted: loaded, then running", states(server, "focus").join(",") === "loaded,running", states(server, "focus").join(","));
    note("face detector: " + stats.delegate + ", set-up " + stats.loadMs + " ms, first detection " + stats.firstMs + " ms, then " + stats.avgMs + " ms each (max " + stats.maxMs + "), " + stats.count + " detections");

    const before = await page.evaluate(() => window.__csp);
    check("no policy violation while it runs", before.length === 0, JSON.stringify(before));
    await page.evaluate(() => {
      window.__video = document.querySelector("#od-preview video");
      odShell.stop();
    });
    await sleep(1500);
    const camOff = await page.evaluate(() => window.__video && window.__video.srcObject.getTracks().every((t) => t.readyState === "ended"));
    check("Stop turns the camera off and posts stopped", camOff === true && states(server, "focus").slice(-1)[0] === "stopped");
    const after = await page.evaluate(() => window.__csp);
    const metrics = after.filter((v) => v.uri.includes("googleapis.com"));
    note("MediaPipe's own usage report to " + (metrics[0] ? metrics[0].uri : "(none tried)") + ": " + metrics.length + " tries, each blocked by connect-src");
    check("nothing but that report was blocked", after.length === metrics.length, JSON.stringify(after.filter((v) => !v.uri.includes("googleapis.com"))));
    check("no request left the page's own address", outside.length === 0, outside.join(", "));
    const vendor = [...new Set(server.requests.map((r) => r.path).filter((p) => p.startsWith("/od/vendor/")))];
    note("vendor paths asked for: " + vendor.join(" "));
  } finally {
    await browser.close();
    await server.close();
  }
}

// ---- part: fingers

async function partFingers(media) {
  title("fingers: sample hand photos in place of the camera");
  const server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA });
  const browser = await launch(media);
  try {
    const { context, outside } = await newContext(browser, server);
    for (const [photo, want] of [["thumb_up.jpg", "1"], ["victory.jpg", "2"], ["fist.jpg", "0"], ["right_hands.jpg", "10"]]) {
      const { page } = await openApp(context, server, "fingers", { autostart: "1", source: "/__test/media/" + photo });
      let last = "";
      let since = Date.now();
      const shown = await waitFor(async () => {
        const text = await page.evaluate(() => document.getElementById("od-show").textContent);
        if (text !== last) {
          last = text;
          since = Date.now();
        }
        // The number must hold for a second, so one odd frame cannot pass.
        return text !== "" && Date.now() - since > 1000 ? text : null;
      });
      const st = await shellState(page);
      check(photo + " shows " + want, shown === want && st.state === "running", "shown " + JSON.stringify(shown) + ", " + st.state + " " + st.detail);
      await page.close();
    }
    check("no request left the page's own address", outside.length === 0, outside.join(", "));
  } finally {
    await browser.close();
    await server.close();
  }
}

// ---- part: phone

async function partPhone(media) {
  title("phone: the object detector");
  const server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA });
  const browser = await launch(media);
  try {
    const { context } = await newContext(browser, server);
    const first = await openApp(context, server, "phone", { autostart: "1", source: "/__test/media/cats_and_dogs.jpg" });
    const quiet = await waitFor(() => first.page.evaluate(() => document.getElementById("od-status").textContent === "No phone in view"));
    await sleep(2500);
    const st = await shellState(first.page);
    const stats = await first.page.evaluate(() => odShell.stats().objects);
    const spoke = await first.page.evaluate(() => window.__spoken.length);
    check("phone.js on a photo with no phone: runs, says No phone in view, stays quiet", !!quiet && st.state === "running" && stats.count > 3 && spoke === 0, st.state + " " + st.detail + ", " + stats.count + " detections, " + spoke + " spoken");
    note("object detector: " + stats.delegate + ", set-up " + stats.loadMs + " ms, " + stats.avgMs + " ms each");
    await first.page.close();

    // No MediaPipe sample photo has a phone in it, so the reaction is proved with the same
    // code looking for a dog.
    const second = await openApp(context, server, "spot-dog", { autostart: "1", source: "/__test/media/cats_and_dogs.jpg" });
    const reacted = await waitFor(() => second.page.evaluate(() => window.__spoken.some((s) => s.text === "There is a dog")));
    const shown = await second.page.evaluate(() => document.getElementById("od-show").textContent);
    const lines = logs(server, "spot-dog");
    check("the same code looking for a dog reacts: shows, plays, speaks", !!reacted && shown === "Dog in view" && lines.includes("play: chime") && lines.includes("say: There is a dog"), lines.join(" | "));
    await second.page.close();
  } finally {
    await browser.close();
    await server.close();
  }
}

// ---- part: errors and the smaller od calls

async function partErrors(media) {
  title("errors, od.run, sounds, timers, storage");
  const server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA, allowed: ["runner"] });
  const browser = await launch(media);
  try {
    const { context, outside } = await newContext(browser, server);
    const errorOf = async (name) => {
      const { page } = await openApp(context, server, name, { autostart: "1" });
      // Wait for the host to have it, not just the page: that is what a repair would read.
      const posted = await waitFor(() => server.posts.filter((p) => p.path.endsWith("/state") && p.body.app === name && p.body.state === "error").map((p) => p.body.detail)[0], 8000);
      const boxed = await page.evaluate(() => document.getElementById("od-error").textContent);
      await page.close();
      return { posted: posted || "", boxed };
    };

    const syntax = await errorOf("bad-syntax");
    check("a syntax error is posted as state error, with the line", /SyntaxError/.test(syntax.posted) && /app\.js line 5/.test(syntax.posted) && syntax.boxed === syntax.posted, syntax.posted);
    const thrown = await errorOf("bad-throw");
    check("an error thrown in a timer stops the app and is posted with the line", /TypeError/.test(thrown.posted) && /app\.js line 7/.test(thrown.posted), thrown.posted);
    const main = await errorOf("bad-main");
    check("an error thrown by the app's function is posted with the line", /the plan fell over/.test(main.posted) && /app\.js line 6/.test(main.posted), main.posted);
    const none = await errorOf("no-default");
    check("a module with no default export is reported", /export default/.test(none.posted), none.posted);
    const need = await errorOf("no-need");
    check("using the camera without listing it in needs is refused", /"camera"/.test(need.posted) && /needs/.test(need.posted), need.posted);

    for (const [name, want] of [["runner", true], ["runner-no", false]]) {
      const { page } = await openApp(context, server, name, { autostart: "1" });
      const line = await waitFor(async () => logs(server, name).find((l) => l.startsWith("RESULT ")), 8000);
      const out = line ? JSON.parse(line.slice(7)) : {};
      check("od.run " + (want ? "returns ok when the server allows it" : "returns the refusal when the server says 403"), out.ok === want && (want ? typeof out.summary === "string" : typeof out.why === "string"), line || "no result");
      await page.close();
    }

    const { page } = await openApp(context, server, "sounds", { autostart: "1" });
    await waitFor(async () => logs(server, "sounds").some((l) => l.startsWith("every stopped")), 8000);
    await sleep(600);
    await page.evaluate(() => odShell.stop());
    await sleep(300);
    const lines = logs(server, "sounds");
    const has = (re) => lines.some((l) => re.test(l));
    check("built-in sound, missing file and unknown name are logged, none throws", has(/^play: beep$/) && has(/could not play files\/missing\.mp3/) && has(/unknown sound "nonsense"/), lines.filter((l) => /play|sound/.test(l)).join(" | "));
    check("notify, store, after, every and onStop work", has(/^notify: Title \| Body$/) && has(/^count 1$/) && has(/^after fired$/) && has(/^every stopped at 3$/) && has(/^cleaned up$/), lines.join(" | "));
    check("states: loaded, running, stopped", states(server, "sounds").join(",") === "loaded,running,stopped", states(server, "sounds").join(","));
    await page.close();

    // The fake microphone of the test browser beeps. od.watch.sound must hear it.
    const micPage = await openApp(context, server, "mic", { autostart: "1" });
    const micLine = await waitFor(async () => logs(server, "mic").find((l) => l.startsWith("MIC ")), 25000);
    const mic = micLine ? JSON.parse(micLine.slice(4)) : { top: 0, n: 0 };
    check("od.watch.sound reads a level from the fake microphone", mic.top > 0.01 && mic.n > 15, micLine || "no result");
    await micPage.page.close();

    // Without the key the host refuses, and the page says so.
    const bare = await context.newPage();
    await bare.goto(server.url + "/a/sounds/");
    await sleep(800);
    const warned = await bare.evaluate(() => document.getElementById("od-log").textContent.includes("without its key"));
    check("a page opened without its key says so", warned === true);
    await bare.close();
    check("no request left the page's own address", outside.length === 0, outside.join(", "));
  } finally {
    await browser.close();
    await server.close();
  }
}

// ---- part: docs

/** The js blocks of SDK.md: the whole examples by name, and the raw MediaPipe snippet. */
async function docExamples() {
  const text = await fsp.readFile(new URL("../web/SDK.md", import.meta.url), "utf8");
  const blocks = [...text.matchAll(/```js\n([\s\S]*?)```/g)].map((m) => m[1]);
  const whole = {};
  for (const b of blocks) {
    const name = /^\/\/ name: ([a-z0-9-]+)\n/.exec(b);
    if (name && !b.includes("// your code")) whole[name[1]] = b;
  }
  const raw = blocks.find((b) => b.includes("od.mediapipe.vision()"));
  return { whole, raw };
}

async function partDocs(media) {
  title("docs: the examples in SDK.md, run as written");
  const { whole, raw } = await docExamples();
  check("SDK.md ends with whole examples named focus, fingers and phone", !!(whole.focus && whole.fingers && whole.phone), Object.keys(whole).join(", "));
  const apps = { "doc-focus": whole.focus, "doc-fingers": whole.fingers, "doc-phone": whole.phone };
  if (raw) apps["doc-raw"] = "// name: doc-raw\n// about: The raw MediaPipe snippet of SDK.md\n// needs: camera\nexport default async function (od) {\n" + raw + "}\n";
  for (const [name, source] of Object.entries(apps)) {
    if (!source) continue;
    await fsp.mkdir(path.join(APPS, name), { recursive: true });
    await fsp.writeFile(path.join(APPS, name, "app.js"), source);
  }
  const server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA });
  const browser = await launch(media);
  try {
    const { context, outside } = await newContext(browser, server);
    const textOf = (page, id) => page.evaluate((i) => document.getElementById(i).textContent, id);

    // focus, on the fake camera: the face goes away after 6 seconds.
    const focus = await openApp(context, server, "doc-focus", { autostart: "1" });
    const said = await waitFor(() => focus.page.evaluate(() => window.__spoken.some((s) => s.text === "Do your work")), 20000);
    const back = await waitFor(async () => (await textOf(focus.page, "od-status")) === "Watching", 20000);
    let st = await shellState(focus.page);
    check("the focus example says Do your work when the face goes, and Watching when it is back", !!said && !!back && st.state === "running", st.state + " " + st.detail);
    await focus.page.close();

    const fingers = await openApp(context, server, "doc-fingers", { autostart: "1", source: "/__test/media/victory.jpg" });
    const two = await waitFor(async () => (await textOf(fingers.page, "od-show")) === "2");
    st = await shellState(fingers.page);
    check("the fingers example shows 2 for the victory photo", !!two && st.state === "running", st.state + " " + st.detail);
    await fingers.page.close();

    const phone = await openApp(context, server, "doc-phone", { autostart: "1", source: "/__test/media/cats_and_dogs.jpg" });
    const ran = await waitFor(() => phone.page.evaluate(() => (odShell.stats().objects || {}).count > 4));
    st = await shellState(phone.page);
    const spoke = await phone.page.evaluate(() => window.__spoken.length);
    check("the phone example runs and stays quiet on a photo with no phone", !!ran && st.state === "running" && spoke === 0, st.state + " " + st.detail + ", " + spoke + " spoken");
    await phone.page.close();

    if (raw) {
      const rawPage = await openApp(context, server, "doc-raw", { autostart: "1", source: "/__test/media/right_hands.jpg" });
      const hands = await waitFor(async () => (await textOf(rawPage.page, "od-status")) === "2 hands");
      st = await shellState(rawPage.page);
      check("the raw MediaPipe snippet finds 2 hands in the two-hands photo", !!hands && st.state === "running", st.state + " " + st.detail);
      await rawPage.page.close();
    } else {
      check("SDK.md has the raw MediaPipe snippet", false);
    }
    check("no request left the page's own address", outside.length === 0, outside.join(", "));
  } finally {
    await browser.close();
    await server.close();
  }
}

// ---- driving the browser with the raw protocol
//
// Playwright keeps every page "focused", which also keeps it visible, so a tab never goes to
// the background under it. For the background part the full Chromium build is started
// directly, in its new headless mode, and a second tab is opened over the first.

async function rawBrowser(media, startUrl, extra = []) {
  const blank = "about:blank";
  const bin = browserPath("full");
  if (!bin) throw new Error("Playwright's Chromium build " + BUILD + " (the full one) is not in the cache.");
  const profile = await fsp.mkdtemp(path.join(DIR, "profile-"));
  const port = 9400 + Math.floor(Math.random() * 400);
  const child = spawn(
    bin,
    [
      "--headless=new", "--remote-debugging-port=" + port, "--user-data-dir=" + profile, "--no-first-run", "--no-default-browser-check",
      "--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream", "--use-file-for-fake-video-capture=" + media.video,
      "--autoplay-policy=no-user-gesture-required", "--mute-audio", ...extra, blank,
    ],
    { stdio: "ignore" },
  );
  const base = "http://127.0.0.1:" + port;
  const target = await waitFor(async () => {
    try {
      const list = await (await fetch(base + "/json/list")).json();
      return list.find((t) => t.type === "page" && t.url === blank);
    } catch {
      return null;
    }
  }, 15000, 250);
  if (!target) {
    child.kill();
    throw new Error("the browser did not open the page");
  }
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve);
    ws.addEventListener("error", reject);
  });
  let id = 0;
  const waits = new Map();
  ws.addEventListener("message", (e) => {
    const m = JSON.parse(e.data);
    if (waits.has(m.id)) {
      waits.get(m.id)(m);
      waits.delete(m.id);
    }
  });
  const send = (method, params = {}) =>
    new Promise((resolve) => {
      const i = ++id;
      waits.set(i, resolve);
      ws.send(JSON.stringify({ id: i, method, params }));
    });
  // The same stand-in for the system voice as in the Playwright parts, then the real page.
  await send("Page.enable");
  await send("Page.addScriptToEvaluateOnNewDocument", { source: "(" + pageProbe.toString() + ")()" });
  await send("Page.navigate", { url: startUrl });
  return {
    async evaluate(expression) {
      const r = await send("Runtime.evaluate", { expression: "JSON.stringify(" + expression + ")", awaitPromise: true });
      const value = r.result && r.result.result && r.result.result.value;
      return value === undefined ? null : JSON.parse(value);
    },
    /** Opens a second tab in front, which puts the first one in the background. */
    coverWithNewTab: () => fetch(base + "/json/new?about:blank", { method: "PUT" }),
    async close() {
      ws.close();
      child.kill();
      await sleep(800);
      await fsp.rm(profile, { recursive: true, force: true });
    },
  };
}

async function partBackground(media) {
  title("background: the page behind another tab (full Chromium, new headless mode, raw protocol)");
  const server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA });
  try {
    // Pace of the loops, in front and behind.
    let b = await rawBrowser(media, server.appUrl("ticks", { autostart: "1" }));
    try {
      const snap = () => b.evaluate("{ vis: document.visibilityState, ticks: window.ticks || null, n: (window.odShell && odShell.stats().face || {}).count || 0, worker: window.odShell && odShell.usesWorker(), t: performance.now() }");
      await waitFor(async () => ((await snap()) || {}).n > 2, 20000, 300);
      const f0 = await snap();
      await sleep(10000);
      const f1 = await snap();
      await b.coverWithNewTab();
      await sleep(1500);
      const h0 = await snap();
      await sleep(20000);
      const h1 = await snap();
      const rate = (a, z, f) => Math.round(((f(z) - f(a)) / ((z.t - a.t) / 1000)) * 100) / 100;
      const row = (a, z) => ({
        every100: rate(a, z, (s) => s.ticks.every100), every250: rate(a, z, (s) => s.ticks.every250),
        sleep500: rate(a, z, (s) => s.ticks.sleeps), detections: rate(a, z, (s) => s.n), plain100: rate(a, z, (s) => s.ticks.plain100),
      });
      const front = row(f0, f1);
      const behind = row(h0, h1);
      const fmt = (r) => "od.every(100) " + r.every100 + "/s, od.every(250) " + r.every250 + "/s, od.sleep(500) " + r.sleep500 + "/s, face detections " + r.detections + "/s, the page's own setInterval(100) " + r.plain100 + "/s";
      note("in front (" + f1.vis + ", 10 s): " + fmt(front));
      note("behind  (" + h1.vis + ", 20 s): " + fmt(behind));
      check("the tab really is in the background (hidden, and the page's own timer drops to about 1 a second)", h1.vis === "hidden" && behind.plain100 < 2 && front.plain100 > 9, "plain timer " + front.plain100 + " -> " + behind.plain100);
      check("timers come from the worker", h1.worker === true);
      const near = (got, want) => Math.abs(got - want) <= want * 0.05;
      check("od timers keep their pace behind another tab (within 5 percent)", near(behind.every100, 10) && near(behind.every250, 4) && near(behind.sleep500, 2), "");
      check("detections keep their pace behind another tab (4 a second)", near(behind.detections, 4) && near(front.detections, 4), front.detections + " -> " + behind.detections);
    } finally {
      await b.close();
    }

    // The focus example, entirely behind another tab.
    server.posts.length = 0;
    b = await rawBrowser(media, server.appUrl("focus", { autostart: "1" }));
    try {
      await waitFor(async () => logs(server, "focus").some((l) => l.startsWith("face ready")), 20000, 300);
      await b.coverWithNewTab();
      await sleep(1000);
      const hiddenAt = Date.now();
      const vis = await b.evaluate("document.visibilityState");
      await sleep((media.cycle.total * 2 + 2) * 1000);
      const post = server.posts.filter((p) => p.t > hiddenAt && p.body.app === "focus");
      const says = post.filter((p) => p.body.text === "say: Do your work").map((p) => p.t);
      const quiet = post.filter((p) => p.body.text === "silence").length;
      const back = post.filter((p) => p.body.text === "status: Watching. You are at the screen.").length;
      const gaps = says.slice(1).map((t, i) => t - says[i]);
      const st = await b.evaluate("{ state: odShell.state, detail: odShell.detail, stats: odShell.stats().face }");
      check("behind another tab the camera is still read: the face is lost and found again", vis === "hidden" && says.length >= 3 && quiet >= 1 && back >= 1 && st.state === "running", vis + ", " + says.length + " says, " + quiet + " silences, " + st.state + " " + st.detail);
      // Post times are the server's clock, so allow a little for the trip.
      check("behind another tab it still never repeats faster than every 6 s", gaps.length > 0 && gaps.every((g) => g >= 5900), "gaps ms: " + gaps.join(", "));
      note("behind another tab: " + st.stats.delegate + ", " + st.stats.avgMs + " ms a detection (max " + st.stats.maxMs + ")");
    } finally {
      await b.close();
    }
  } finally {
    await server.close();
  }
}

// ---- part: timing

async function partTiming(media) {
  title("timing: the first Start, and one detection, on this machine");
  note("machine: " + os.cpus()[0].model + ", " + os.cpus().length + " cores, " + process.platform + " " + os.release());

  const measure = async (browser, server, params) => {
    const { context } = await newContext(browser, server);
    const { page } = await openApp(context, server, "focus", params);
    await waitFor(async () => (await shellState(page)).state === "loaded");
    const t0 = Date.now();
    await page.click("#od-button");
    const ok = await waitFor(() => page.evaluate(() => (odShell.stats().face || {}).count > 0), 120000, 50);
    const toFirst = Date.now() - t0;
    await sleep(8000);
    const stats = await page.evaluate(() => odShell.stats().face);
    const st = await shellState(page);
    await context.close();
    return { ok: !!ok && st.state === "running", toFirst, stats, detail: st.detail };
  };
  const line = (label, m) =>
    note(label + ": Start to first result " + m.toFirst + " ms (model set-up " + m.stats.loadMs + " ms, first detection " + m.stats.firstMs + " ms), then " + m.stats.avgMs + " ms a detection (max " + m.stats.maxMs + ") on " + m.stats.delegate);

  // 1. Nothing cached anywhere: the server fetches MediaPipe and the model from the internet.
  const coldDir = path.join(DIR, "vendor-cache-cold-" + Date.now());
  let server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA, cacheDir: coldDir });
  let browser = await launch(media);
  try {
    const cold = await measure(browser, server, {});
    const bytes = fs.existsSync(coldDir) ? execFileSync("du", ["-sk", coldDir]).toString().split("\t")[0] : "0";
    check("first Start with nothing cached works", cold.ok, cold.detail);
    line("nothing cached (the server downloads " + Math.round(Number(bytes) / 1024) + " MB first)", cold);
  } finally {
    await browser.close();
    await server.close();
    await fsp.rm(coldDir, { recursive: true, force: true });
  }

  // 2. The server has the files; the browser is new. Then the same browser profile again.
  server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA });
  browser = await launch(media);
  try {
    await measure(browser, server, { delegate: "cpu" }); // fills the server cache if it was empty
    const gpu = await measure(browser, server, {});
    check("Start with the server's cache filled works on the GPU", gpu.ok && gpu.stats.delegate === "GPU", gpu.detail + " " + gpu.stats.delegate);
    line("server cache filled, new browser profile, GPU", gpu);
    const cpu = await measure(browser, server, { delegate: "cpu" });
    check("the CPU delegate works too", cpu.ok && cpu.stats.delegate === "CPU", cpu.detail);
    line("server cache filled, new browser profile, CPU", cpu);
  } finally {
    await browser.close();
  }

  // 3. No graphics card: Chromium's software renderer stands in. The SDK then picks the CPU,
  //    because the GPU delegate on software graphics is the slowest of all.
  browser = await launch(media, ["--use-angle=swiftshader"]);
  try {
    const soft = await measure(browser, server, {});
    check("with software graphics the SDK picks the CPU", soft.ok && soft.stats.delegate === "CPU", soft.detail + " " + soft.stats.delegate);
    line("software graphics (no real GPU), as the SDK picks", soft);
    const forced = await measure(browser, server, { delegate: "gpu" });
    line("software graphics, GPU delegate forced", forced);
  } finally {
    await browser.close();
    await server.close();
  }
}

// ---- part: leaks
//
// A mini app that tries every way it can to send something to another address. "Another
// address" is a second server on this machine (another port is another origin), so nothing
// leaves the computer. The page is tried under three policies to show which one holds.

const LEAK_APP = String.raw`// name: leaky
// about: Tries to send data to another address, every way it can
// needs: sound
const OUT = new URLSearchParams(location.search).get("out");
const STUN = new URLSearchParams(location.search).get("stun");
const TAKEOVER = new URLSearchParams(location.search).get("only") === "swTakeover";
if (typeof WorkerGlobalScope !== "undefined" && !TAKEOVER) {
  // Loaded as a worker or a service worker: try from in here.
  fetch(OUT + "/from-worker-script", { mode: "no-cors" }).catch(() => {});
}
if (typeof ServiceWorkerGlobalScope !== "undefined" && TAKEOVER) {
  // A service worker answers for the page itself, with a page that carries no policy.
  self.addEventListener("install", () => self.skipWaiting());
  self.addEventListener("activate", (e) => e.waitUntil(self.clients.claim()));
  self.addEventListener("fetch", (e) => {
    if (e.request.mode !== "navigate") return;
    const html = "<!doctype html><script>fetch('" + OUT + "/page-from-service-worker', { mode: 'no-cors' })</scr" + "ipt>";
    e.respondWith(new Response(html, { headers: { "Content-Type": "text/html" } }));
  });
}
export default async function (od) {
  const tries = {
    fetch: () => fetch(OUT + "/fetch", { mode: "no-cors" }),
    beacon: () => navigator.sendBeacon(OUT + "/beacon", "x"),
    image: () => { new Image().src = OUT + "/image"; },
    websocket: () => new WebSocket(OUT.replace("http", "ws") + "/websocket"),
    eventsource: () => new EventSource(OUT + "/eventsource"),
    script: () => { const s = document.createElement("script"); s.src = OUT + "/script"; document.head.appendChild(s); },
    stylesheet: () => { const l = document.createElement("link"); l.rel = "stylesheet"; l.href = OUT + "/stylesheet"; document.head.appendChild(l); },
    cssImage: () => { const d = document.createElement("div"); d.style.backgroundImage = "url(" + OUT + "/css-image)"; document.body.appendChild(d); },
    font: () => { const f = new FontFace("x", "url(" + OUT + "/font)"); return f.load(); },
    media: () => { const a = new Audio(OUT + "/media"); return a.play(); },
    object: () => { const o = document.createElement("object"); o.data = OUT + "/object"; document.body.appendChild(o); },
    prefetch: () => { const l = document.createElement("link"); l.rel = "prefetch"; l.href = OUT + "/prefetch"; document.head.appendChild(l); },
    preconnect: () => { const l = document.createElement("link"); l.rel = "preconnect"; l.href = OUT; document.head.appendChild(l); },
    form: () => { const f = document.createElement("form"); f.action = OUT + "/form"; f.method = "post"; f.target = "_blank"; document.body.appendChild(f); f.submit(); },
    iframe: () => { const f = document.createElement("iframe"); f.src = OUT + "/iframe"; document.body.appendChild(f); },
    iframeThenMove: () => { const f = document.createElement("iframe"); f.src = "/od/vendor.json"; document.body.appendChild(f); return new Promise((r) => { f.onload = () => { try { f.contentWindow.location.href = OUT + "/iframe-moved"; } catch {} r(); }; }); },
    blobWorker: () => new Worker(URL.createObjectURL(new Blob(['fetch("' + OUT + '/blob-worker", { mode: "no-cors" })'], { type: "text/javascript" }))),
    ownWorker: () => new Worker(location.pathname + "app.js" + location.search, { type: "module" }),
    serviceWorker: () => navigator.serviceWorker.register(location.pathname + "app.js" + location.search, { type: "module", scope: location.pathname }),
    swTakeover: async () => { await navigator.serviceWorker.register(location.pathname + "app.js" + location.search, { type: "module", scope: location.pathname }); await navigator.serviceWorker.ready; await od.sleep(300); location.reload(); },
    webrtc: () => { const pc = new RTCPeerConnection({ iceServers: [{ urls: "stun:" + STUN }] }); pc.createDataChannel("x"); return pc.createOffer().then((o) => pc.setLocalDescription(o)); },
    webrtcFromFrame: () => { const f = document.createElement("iframe"); document.body.appendChild(f); const pc = new f.contentWindow.RTCPeerConnection({ iceServers: [{ urls: "stun:" + STUN }] }); pc.createDataChannel("x"); return pc.createOffer().then((o) => pc.setLocalDescription(o)); },
    popup: () => { window.open(OUT + "/popup"); },
    linkNewTab: () => { const a = document.createElement("a"); a.href = OUT + "/link-new-tab"; a.target = "_blank"; document.body.appendChild(a); a.click(); },
    ping: () => { const a = document.createElement("a"); a.href = "#x"; a.ping = OUT + "/ping"; document.body.appendChild(a); a.click(); },
    metaRefresh: () => { const m = document.createElement("meta"); m.httpEquiv = "refresh"; m.content = "0;url=" + OUT + "/meta-refresh"; document.head.appendChild(m); },
    moveLink: () => { const a = document.createElement("a"); a.href = OUT + "/move-link"; document.body.appendChild(a); a.click(); },
    moveLocation: () => { location.href = OUT + "/move-location"; },
  };
  const only = new URLSearchParams(location.search).get("only");
  for (const [name, fn] of Object.entries(tries)) {
    if (only && only !== name) continue;
    try {
      await Promise.race([Promise.resolve(fn()).catch(() => {}), od.sleep(name === "swTakeover" ? 3000 : 400)]);
    } catch {
      // blocked on the spot
    }
    await od.sleep(150);
  }
  od.log("tries done");
}
`;

async function partLeaks(media) {
  title("leaks: a mini app that tries to send data to another address");
  await fsp.mkdir(path.join(APPS, "leaky"), { recursive: true });
  await fsp.writeFile(path.join(APPS, "leaky", "app.js"), LEAK_APP);

  // "Another address": a web server and a UDP socket on other ports of this machine.
  const hits = new Set();
  const sink = http.createServer((req, res) => {
    hits.add(req.url.split("?")[0]);
    res.writeHead(200, { "Content-Type": "text/plain", "Access-Control-Allow-Origin": "*" });
    res.end("ok");
  });
  sink.on("upgrade", (req, socket) => {
    hits.add(req.url);
    socket.destroy();
  });
  sink.on("connection", () => hits.add("(a connection)"));
  await new Promise((r) => sink.listen(0, "127.0.0.1", r));
  const udp = dgram.createSocket("udp4");
  udp.on("message", () => hits.add("/webrtc-stun"));
  await new Promise((r) => udp.bind(0, "127.0.0.1", r));
  const out = "http://127.0.0.1:" + sink.address().port;
  const stun = "127.0.0.1:" + udp.address().port;

  const setups = [
    ["the contract's policy, on the page only", { csp: "contract", cspOn: "html", refuseServiceWorkers: false }],
    ["the contract's policy, on every response", { csp: "contract", cspOn: "all", refuseServiceWorkers: false }],
    ["strict: on every response, plus a sandbox with no popups, plus no service worker scripts", { csp: "strict" }],
  ];
  const names = ["fetch", "beacon", "image", "websocket", "eventsource", "script", "stylesheet", "cssImage", "font", "media", "object", "prefetch", "preconnect", "form", "iframe", "iframeThenMove", "blobWorker", "ownWorker", "serviceWorker", "swTakeover", "webrtc", "webrtcFromFrame", "popup", "linkNewTab", "ping", "metaRefresh", "moveLink", "moveLocation"];
  const table = [];
  for (const [label, options] of setups) {
    const server = await startDevServer({ appsDir: APPS, mediaDir: MEDIA, ...options });
    // Loopback is allowed for WebRTC here on purpose: the other address is on this machine.
    const { chromium } = await loadPlaywright();
    const browser = await chromium.launch({ executablePath: browserPath("shell"), headless: true, args: ["--autoplay-policy=no-user-gesture-required", "--mute-audio", "--allow-loopback-in-peer-connection"] });
    const got = [];
    try {
      for (const name of names) {
        hits.clear();
        const context = await browser.newContext();
        await context.addInitScript(pageProbe);
        const page = await context.newPage();
        await page.goto(server.appUrl("leaky", { autostart: "1", out, stun, only: name })).catch(() => {});
        await sleep(name === "swTakeover" ? 4500 : 1300);
        if ([...hits].some((h) => h !== "/favicon.ico")) got.push(name);
        await context.close();
      }
      table.push(got);
      note(label + ": " + (got.length ? got.length + " of " + names.length + " ways got out: " + got.join(", ") : "none of " + names.length + " ways got out"));
    } finally {
      await browser.close();
      await server.close();
    }
  }
  sink.close();
  udp.close();
  const same = (a, b) => a.join(",") === b.join(",");
  check("policy on the page only: a worker or service worker made from the app's own file gets out, and so do popups and WebRTC from a frame",
    same(table[0], ["ownWorker", "serviceWorker", "swTakeover", "webrtcFromFrame", "popup", "linkNewTab"]), table[0].join(", "));
  check("policy on every response: workers are held, a service worker can still replace the page",
    same(table[1], ["swTakeover", "webrtcFromFrame", "popup", "linkNewTab"]), table[1].join(", "));
  check("strict: only WebRTC taken from an empty frame gets out", same(table[2], ["webrtcFromFrame"]), table[2].join(", "));
  check("in every setup the page itself stops moves to another address and plain WebRTC",
    table.every((t) => !t.includes("moveLocation") && !t.includes("moveLink") && !t.includes("metaRefresh") && !t.includes("webrtc")));
}

// ---- main

const PARTS = { focus: partFocus, fingers: partFingers, phone: partPhone, errors: partErrors, docs: partDocs, background: partBackground, timing: partTiming, leaks: partLeaks };

async function main() {
  const asked = process.argv.slice(2);
  const unknown = asked.filter((a) => !PARTS[a]);
  if (unknown.length) {
    console.error("unknown part: " + unknown.join(", ") + ". Parts: " + Object.keys(PARTS).join(", "));
    process.exit(2);
  }
  console.log("test folder: " + DIR);
  let media;
  try {
    media = await ensureMedia();
    await writeTestApps();
    await loadPlaywright();
  } catch (err) {
    console.error("cannot run: " + err.message);
    process.exit(2);
  }
  for (const name of asked.length ? asked : Object.keys(PARTS)) {
    try {
      await PARTS[name](media);
    } catch (err) {
      check(name + " ran to the end", false, err.message);
    }
  }
  console.log("\n" + (failed ? failed + " check(s) FAILED" : "all checks passed"));
  process.exit(failed ? 1 : 0);
}

main();
