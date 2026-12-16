// One frame of the film: node still.mjs <ms> <out.png>
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import path from "node:path";
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_PATH || "playwright");
const [ms = "0", out = "still.png", scale = "1"] = process.argv.slice(2);
const browser = await chromium.launch(process.env.CHROME_PATH ? { executablePath: process.env.CHROME_PATH } : {});
const page = await (await browser.newContext({ viewport: { width: 1280, height: 720 }, deviceScaleFactor: Number(scale) })).newPage();
page.on("pageerror", (e) => console.error("page error:", e.message));
await page.goto(pathToFileURL(path.resolve("video.html")).href);
for (const t of ms.split(",")) {
  await page.evaluate((t) => window.seek(t), Number(t));
  const file = ms.includes(",") ? out.replace(".png", `-${t}.png`) : out;
  await page.screenshot({ path: file });
  console.log(file);
}
await browser.close();
