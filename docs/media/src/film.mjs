// Renders the film frame by frame: node film.mjs <frames-dir> [fps] [scale]
// Then: ffmpeg -framerate 30 -i <frames-dir>/%05d.jpg -c:v libx264 -preset slow -crf 19 -pix_fmt yuv420p -movflags +faststart out.mp4
// README.md in this folder has every command, the GIFs included.
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import fs from "node:fs";
import path from "node:path";
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_PATH || "playwright");
const [dir = "frames", fps = "30", scale = "1.5", from = "0", to = ""] = process.argv.slice(2);
fs.mkdirSync(dir, { recursive: true });
const browser = await chromium.launch(process.env.CHROME_PATH ? { executablePath: process.env.CHROME_PATH } : {});
const page = await (await browser.newContext({ viewport: { width: 1280, height: 720 }, deviceScaleFactor: Number(scale) })).newPage();
page.on("pageerror", (e) => { console.error("page error:", e.message); process.exitCode = 1; });
await page.goto(pathToFileURL(path.resolve("video.html")).href);
const duration = await page.evaluate(() => window.DURATION);
const start = Number(from), end = to ? Number(to) : duration;
const n = Math.ceil(((end - start) / 1000) * Number(fps));
for (let i = 0; i < n; i++) {
  await page.evaluate((t) => window.seek(t), start + (i * 1000) / Number(fps));
  await page.screenshot({ path: path.join(dir, String(i).padStart(5, "0") + ".jpg"), type: "jpeg", quality: 93 });
}
await browser.close();
console.log(`${n} frames, ${((end - start) / 1000).toFixed(1)} s`);
