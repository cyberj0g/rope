// Regenerate the app icons: `npm run --prefix web icons`.
//
// The mark is the one the page favicon already uses. The manifest and the iOS
// Home Screen icon need real PNGs, so Chromium renders the SVG at the exact
// size. Point ROPE_ICON_BROWSER at a Chrome/Chromium build when Playwright's
// own browser has not been installed (npm exec --prefix web -- playwright install chromium).
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";

const here = path.dirname(fileURLToPath(import.meta.url));

// `square` fills the whole canvas: iOS rounds Home Screen icons itself and
// paints the transparent corners white.
function logo(size, square) {
  const box = square
    ? `<rect width="24" height="24" fill="#0f1115"/>`
    : `<rect width="24" height="24" rx="6" fill="#0f1115"/>`;
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 24 24">`
    + `${box}<path d="M7 12h10M8 8h8M9.5 16h5" stroke="#4f8cff" stroke-width="2" stroke-linecap="round"/></svg>`;
}

const targets = [
  ["apple-touch-icon.png", 180, true],
  ["icon-192.png", 192, false],
  ["icon-512.png", 512, false],
];

async function launch() {
  const executablePath = process.env.ROPE_ICON_BROWSER || undefined;
  try {
    return await chromium.launch({ executablePath });
  } catch (err) {
    if (executablePath) throw err;
    return await chromium.launch({ executablePath: "/usr/bin/google-chrome" });
  }
}

const browser = await launch();
for (const [file, size, square] of targets) {
  const page = await browser.newPage({ viewport: { width: size, height: size }, deviceScaleFactor: 1 });
  await page.setContent(`<!doctype html><meta charset="utf-8"><style>html,body{margin:0;background:none}</style>${logo(size, square)}`);
  const png = await page.screenshot({ clip: { x: 0, y: 0, width: size, height: size }, omitBackground: !square });
  fs.writeFileSync(path.join(here, file), png);
  console.log(`${file} ${size}x${size} ${png.length} bytes`);
  await page.close();
}
await browser.close();
