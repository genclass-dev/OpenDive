// Renders the README artwork: node render.mjs <page.html> <out.png> [width] [height]
// Needs Playwright with Chromium (npm i playwright). The pages are plain HTML and CSS.
// PLAYWRIGHT_PATH and CHROME_PATH point at an existing install when it is not a dependency here.
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import path from "node:path";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT_PATH || "playwright");

const [page, out, w = "900", h = "360"] = process.argv.slice(2);
if (!page || !out) {
  console.error("usage: node render.mjs <page.html> <out.png> [width] [height]");
  process.exit(2);
}
const browser = await chromium.launch(process.env.CHROME_PATH ? { executablePath: process.env.CHROME_PATH } : {});
const ctx = await browser.newContext({ viewport: { width: Number(w), height: Number(h) }, deviceScaleFactor: 2 });
const tab = await ctx.newPage();
await tab.goto(pathToFileURL(path.resolve(page)).href);
await tab.waitForTimeout(150);
await tab.screenshot({ path: out, omitBackground: false });
await browser.close();
console.log(out);
