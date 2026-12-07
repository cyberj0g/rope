#!/usr/bin/env node
// Headless e2e for the Rope web UI: drives the real server (scripted model)
// in a mobile-viewport Chromium and captures screenshots for review.
//
//   node tests/web/e2e.mjs [--browser=/path/to/chrome] [--port=8791]
//
// Screenshots land in tests/web/shots/. The driver exits non-zero when an
// assertion fails.

import { spawn, spawnSync } from "node:child_process";
import { createRequire } from "node:module";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, "..", "..");
const shotsDir = path.join(here, "shots");
fs.mkdirSync(shotsDir, { recursive: true });

const args = Object.fromEntries(process.argv.slice(2).map(a => {
  const i = a.indexOf("=");
  return i < 0 ? [a, true] : [a.slice(0, i), a.slice(i + 1)];
}));

/* ---------- runtime: node + patchright-core from the embedded archive ---------- */
function runtimeDir() {
  if (process.env.ROPE_E2E_RUNTIME) return process.env.ROPE_E2E_RUNTIME;
  const dir = path.join(os.tmpdir(), "rope-e2e-runtime");
  if (!fs.existsSync(path.join(dir, "node_modules", "patchright-core"))) {
    const tar = fs.readdirSync(path.join(repoRoot, "browser-runtime"))
      .find(f => f.endsWith(".tar.gz"));
    if (!tar) throw new Error("no browser-runtime archive found");
    fs.mkdirSync(dir, { recursive: true });
    spawnSync("tar", ["xzf", path.join(repoRoot, "browser-runtime", tar), "-C", dir], { stdio: "inherit" });
  }
  return dir;
}
const requireFromRuntime = createRequire(path.join(runtimeDir(), "node_modules", "patchright-core", "package.json"));
const { chromium } = requireFromRuntime("patchright-core");

function browserExecutable() {
  return args["--browser"]
    || process.env.ROPE_E2E_BROWSER
    || ["/usr/bin/google-chrome", "/usr/bin/chromium",
        path.join(os.homedir(), ".cache", "ms-playwright", "chromium-1234", "chrome-linux64", "chrome")]
      .find(p => fs.existsSync(p));
}

/* ---------- tiny PNG encoder (solid two-tone test image) ---------- */
function crc32(buf) {
  let c, table = crc32.table || (crc32.table = Int32Array.from({ length: 256 }, (_, n) => {
    c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    return c;
  }));
  let out = -1;
  for (const b of buf) out = (out >>> 8) ^ table[(out ^ b) & 0xff];
  return (out ^ -1) >>> 0;
}
function pngChunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body));
  return Buffer.concat([len, body, crc]);
}
function makePng(width, height) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; ihdr[9] = 6; // 8-bit RGBA
  const raw = Buffer.alloc(height * (1 + width * 4));
  for (let y = 0; y < height; y++) {
    const row = y * (1 + width * 4);
    raw[row] = 0;
    for (let x = 0; x < width; x++) {
      const p = row + 1 + x * 4;
      const corner = x < width / 2 && y < height / 2;
      raw[p] = corner ? 0x4f : 0x14; raw[p + 1] = corner ? 0x8c : 0x2b; raw[p + 2] = corner ? 0xff : 0x4a; raw[p + 3] = 0xff;
    }
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", zlib.deflateSync(raw)),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

/* ---------- e2e server ---------- */
function startServer(port) {
  const bin = path.join(repoRoot, "target", "debug", "examples", "e2e_server");
  const built = spawnSync("cargo", ["build", "--locked", "--example", "e2e_server"], { cwd: repoRoot, stdio: "inherit" });
  if (built.status !== 0) throw new Error("failed to build the e2e server");
  const child = spawn(bin, [], {
    cwd: repoRoot,
    env: { ...process.env, ROPE_E2E_PORT: String(port || 0), ROPE_E2E_TOKEN: "e2e-token" },
  });
  let buffer = "";
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("e2e server did not start")), 30000);
    const onData = chunk => {
      buffer += chunk.toString();
      if (!buffer.includes("\nready")) return;
      clearTimeout(timer);
      const url = /e2e server on (http:\/\/\S+)/.exec(buffer)?.[1];
      if (!url) return reject(new Error("e2e server address missing:\n" + buffer));
      child.stdout.off("data", onData);
      resolve({ child, url: url.replace(/\/$/, ""), project: /project: (\S+)/.exec(buffer)?.[1] });
    };
    child.stdout.on("data", onData);
    child.stderr.on("data", d => process.env.ROPE_E2E_DEBUG && process.stderr.write(d));
    child.on("exit", code => code && reject(new Error(`e2e server exited ${code}`)));
  });
}

/* ---------- driver helpers ---------- */
const failures = [];
const screenshots = [];
function fail(msg) {
  failures.push(msg);
  console.error(`  FAIL: ${msg}`);
}
function ok(msg) { console.log(`  ok: ${msg}`); }
async function shot(page, name) {
  const file = path.join(shotsDir, name);
  await page.screenshot({ path: file });
  screenshots.push(file);
  console.log(`  shot: ${name}`);
}
async function waitFor(page, probe, what, timeout = 30000, arg) {
  const deadline = Date.now() + timeout;
  for (;;) {
    if (await page.evaluate(probe, arg)) return true;
    if (Date.now() > deadline) { fail(`timeout waiting for ${what}`); return false; }
    await new Promise(r => setTimeout(r, 200));
  }
}
const runningProbe = () => document.body.dataset.turn !== "";
const idleProbe = () =>
  document.body.dataset.snapshot === "1" &&
  document.body.dataset.turn === "" &&
  document.body.dataset.phase === "idle";
async function sendPrompt(page, text) {
  const beforeUsers = await page.evaluate(() => document.querySelectorAll(".msg.user").length);
  await page.click("#input");
  await page.fill("#input", text);
  await page.keyboard.press("Enter");
  await waitFor(page, n => document.querySelectorAll(".msg.user").length > n, `message "${text}" accepted`, 30000, beforeUsers);
  await waitFor(page, idleProbe, `turn "${text}" to finish`);
}
async function closeCam(page) {
  await page.click("#camCancel").catch(() => {});
  await page.evaluate(() => document.getElementById("camera").classList.remove("on"));
}
async function attachImage(pg, file) {
  const [fileChooser] = await Promise.all([
    pg.waitForEvent("filechooser", { timeout: 10000 }),
    pg.click("#attachBtn"),
  ]);
  await fileChooser.setFiles(file);
  await waitFor(pg, () => document.querySelectorAll("#plates .plate").length >= 1, "attachment plate for " + file);
}
// Upload the named plate in the current session (if not already uploaded)
// and resolve its stored path + session.
async function uploadedAttachment(page, name) {
  return mainEval(`(async () => {
    const R = window.__rope;
    const a = R.attachments.find(x => x.file && x.file.name === __a);
    if (!a) return null;
    if (!a.path) await R.uploadAttachment(a, R.state.selected);
    return a.path ? { path: a.path, session: a.pathSession } : null;
  })()`, name);
}

/* ---------- scenario ---------- */
const port = args["--port"] || 0;
const server = await startServer(port).catch(e => { console.error(e.message); process.exit(1); });
console.log(`server: ${server.url}`);

const browser = await chromium.launch({
  executablePath: browserExecutable(),
  headless: true,
  args: ["--no-sandbox", "--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"],
});
const context = await browser.newContext({
  viewport: { width: 390, height: 844 },
  deviceScaleFactor: 2,
  isMobile: true,
  hasTouch: true,
  userAgent: "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Mobile Safari/537.36",
});
const page = await context.newPage();
const pageErrors = [];
let rawRequests = 0;
page.on("websocket", ws => ws.on("framesent", frame => {
  try { if (JSON.parse(frame.payload).type === "raw_request") rawRequests++; } catch {}
}));
// set by scenario 26 before its intentional anonymous file probe, so
// the expected 401 resource error Chromium logs is not counted as a failure.
let expectOneFile401 = false;
context.on("response", r => {
  if (r.status() >= 400) console.error("  [http]", r.status(), r.request().method(), r.url().slice(0, 120));
});
page.on("pageerror", e => { pageErrors.push(String(e)); console.error("  [pageerror]", String(e).slice(0, 400)); });
page.on("console", m => {
  if (m.type() === "error") {
    const t = m.text();
    if (expectOneFile401 && t.includes("401")) {
      expectOneFile401 = false;
      return;
    }
    pageErrors.push(t);
    console.error("  [console-error]", t.slice(0, 400));
  }
});

// The driver's default evaluate world cannot see the page script's globals,
// so main-world access (window.__rope and friends) goes through CDP.
const cdp = await context.newCDPSession(page);
async function mainEvalOn(session, expr, arg = undefined) {
  const r = await session.send("Runtime.evaluate", {
    expression: `((__a) => { return (${expr}); })(${JSON.stringify(arg)})`,
    returnByValue: true,
    awaitPromise: true,
  });
  if (r.exceptionDetails) {
    throw new Error((r.exceptionDetails.exception && r.exceptionDetails.exception.description) || r.exceptionDetails.text || "main-world eval failed");
  }
  return r.result.value;
}
async function mainEval(expr, arg = undefined) { return mainEvalOn(cdp, expr, arg); }
async function waitForMain(expr, what, timeout = 30000, arg) {
  const deadline = Date.now() + timeout;
  for (;;) {
    if (await mainEval(expr, arg)) return true;
    if (Date.now() > deadline) { fail(`timeout waiting for ${what}`); return false; }
    await new Promise(t => setTimeout(t, 200));
  }
}

const pngFile = path.join(shotsDir, "test-image.png");
fs.writeFileSync(pngFile, makePng(160, 110));

try {
  console.log("1. auth screen");
  await page.goto(server.url, { waitUntil: "domcontentloaded" });
  await waitFor(page, () => document.getElementById("auth").style.display !== "none" && document.getElementById("app").classList.contains("on") === false, "auth screen");
  await shot(page, "01-auth.png");
  await page.fill("#authToken", "wrong-token");
  await page.click("#authGo");
  await waitFor(page, () => document.getElementById("authError").textContent.length > 0, "auth error");
  ok("wrong token rejected, back at auth");
  await page.fill("#authToken", "e2e-token");
  await page.click("#authGo");
  await waitFor(page, () => document.getElementById("app").classList.contains("on") && document.getElementById("tbPhase").className === "idle", "connected");
  await shot(page, "02-empty.png");
  ok("connected with e2e-token");

  console.log("2. first turn: markdown showcase");
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar opens");
  await page.click("#newChat");
  await waitFor(page, () => !document.getElementById("app").classList.contains("side-open"), "sidebar closes after new chat");
  await sendPrompt(page, "Show me everything you can render");
  const md = await page.evaluate(() => ({
    h1: !!document.querySelector(".msg .md h1"),
    h2: !!document.querySelector(".msg .md h2"),
    table: !!document.querySelector(".msg .md table"),
    pre: !!document.querySelector(".msg .md pre code"),
    quote: !!document.querySelector(".msg .md blockquote"),
    link: !!document.querySelector(".msg .md a"),
    strong: !!document.querySelector(".msg .md strong"),
    thinking: !!document.querySelector("details.sec.thinking"),
  }));
  for (const [k, v] of Object.entries(md)) if (!v) fail(`markdown showcase missing: ${k}`);
  ok("showcase rendered: " + JSON.stringify(md));
  await shot(page, "03-showcase.png");

  console.log("raw request: lazy mobile dialog, search, folding, and dismissal");
  if (rawRequests !== 0) fail("raw payload requested before opening the viewer");
  await page.locator(".msg.assistant .raw-button").last().click();
  await waitFor(page, () => document.querySelector(".raw-tree .raw-branch"), "raw JSON loaded");
  if (rawRequests !== 1) fail("opening raw should fetch exactly one request");
  const rawText = await page.locator(".raw-tree").textContent();
  if (!rawText.includes("Show me everything you can render") || !rawText.includes('"tools"')) fail("raw viewer omitted model input or tool schemas");
  const dialogSize = await page.locator(".raw-dialog").boundingBox();
  if (dialogSize.width > 390 || dialogSize.height > 844) fail("raw viewer overflows mobile viewport");
  await page.locator(".raw-dialog [data-expand]").click();
  if (await page.locator(".raw-branch:not([open])").count()) fail("Expand all left closed nodes");
  await page.locator(".raw-dialog [data-collapse]").click();
  if (await page.locator(".raw-branch[open]").count()) fail("Collapse all left open nodes");
  await page.locator(".raw-dialog input").fill("everything you can render");
  if (!await page.locator(".raw-match").count()) fail("search did not reveal a collapsed value");
  await shot(page, "raw-mobile.png");
  await page.locator(".raw-dialog input").fill("no-match-raw-sentinel");
  if (!(await page.locator(".raw-note").textContent()).includes("0 matching")) fail("missing empty search feedback");
  await page.keyboard.press("Escape");
  await waitFor(page, () => !document.querySelector(".raw-dialog"), "raw dialog closed");
  ok("raw JSON is fetched only on demand; mobile search and folding work");

  console.log("3. thinking + tool sections (content revealed on first expand)");
  const thinkingRendered = await page.evaluate(() => {
    const el = document.querySelector("details.sec.thinking");
    if (el) el.open = true;
    return !!el;
  });
  if (!thinkingRendered) fail("thinking section not rendered");
  // The content arrives via a reveal round-trip on first expand; poll for it.
  await waitFor(page, () => (document.querySelector("details.sec.thinking")?.textContent || "").includes("showcase"),
    "thinking content fetched on first expand");
  await shot(page, "04-thinking.png");
  await sendPrompt(page, "Read notes.md and summarize it");
  // #15: a section the user expanded must stay expanded when new blocks arrive.
  const thinkingStillOpen = await page.evaluate(() => {
    const el = document.querySelector("details.sec.thinking");
    return el ? el.open : null;
  });
  if (thinkingStillOpen !== true) fail("expanded thinking section collapsed when the next turn arrived (#15)");
  ok("expanded sections survive new blocks (#15)");
  await page.evaluate(() => { const el = document.querySelector("details.sec.tool"); if (el) el.open = true; });
  await waitFor(page, () => {
    const txt = document.querySelector("details.sec.tool")?.textContent || "";
    return txt.includes("notes.md") && txt.includes("rope: a rope for coding");
  }, "read tool args + output fetched on first expand");
  const toolStillOpen = await page.evaluate(() => document.querySelector("details.sec.tool")?.open);
  if (toolStillOpen !== true) fail("revealed tool section lost its open state");
  ok("read tool section shows args + output after reveal");
  await shot(page, "05-tool.png");

  console.log("4. approval flow");
  await page.fill("#input", "Run the echo command");
  await page.keyboard.press("Enter");
  await waitFor(page, () => document.getElementById("approval").classList.contains("on"), "approval card");
  const appr = await page.evaluate(() => ({
    title: document.getElementById("apprTitle").textContent,
    args: document.getElementById("apprArgs").textContent,
  }));
  if (!appr.title.includes("shell")) fail("approval card does not name the shell tool: " + appr.title);
  if (!appr.args.includes("hello from rope")) fail("approval card does not show arguments");
  ok("approval card: " + appr.title);
  await shot(page, "06-approval.png");
  await page.click('#approval [data-decision="allow_once"]');
  await waitFor(page, idleProbe, "shell turn after approval");
  const shellOut = await waitFor(page, () => {
    document.querySelectorAll("details.sec.tool").forEach(t => (t.open = true));
    return [...document.querySelectorAll("details.sec.tool")].some(t =>
      (t.querySelector(".toolout")?.textContent || "").includes("hello from rope"));
  }, "shell tool output revealed on first expand");
  if (!shellOut) fail("shell output not visible after approval");
  ok("shell approved and output rendered");
  await shot(page, "07-shell.png");

  console.log("5. plan sheet");
  await sendPrompt(page, "Show me the plan");
  const chipPlanVisible = await page.evaluate(() => !document.getElementById("chipPlan").hidden);
  if (!chipPlanVisible) fail("plan chip not visible after plan turn");
  await page.click("#chipPlan");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "plan sheet");
  const planText = await page.evaluate(() => document.getElementById("sheetBody").textContent);
  if (!planText.includes("headless e2e validation")) fail("plan sheet missing steps");
  ok("plan sheet shows steps");
  await shot(page, "08-plan.png");
  await page.click("#sheetX");
  await waitFor(page, () => !document.getElementById("sheetWrap").classList.contains("on"), "sheet closed");

  console.log("6. git sheet");
  await page.click("#chipGit");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "git sheet");
  const gitText = await page.evaluate(() => document.getElementById("sheetBody").textContent);
  if (!gitText.includes("notes.md")) fail("git sheet missing modified notes.md");
  if (!gitText.includes("web.md")) fail("git sheet missing untracked web.md");
  ok("git sheet shows working tree");
  await shot(page, "09-git.png");
  await page.click("#sheetX");
  await waitFor(page, () => !document.getElementById("sheetWrap").classList.contains("on"), "sheet closed");

  console.log("7. image attachment");
  const [fileChooser] = await Promise.all([
    page.waitForEvent("filechooser", { timeout: 10000 }),
    page.click("#attachBtn"),
  ]);
  await fileChooser.setFiles(pngFile);
  await waitFor(page, () => document.querySelectorAll("#plates .plate").length === 1, "attachment plate");
  await sendPrompt(page, "What is in this image?");
  const imgCount = await page.evaluate(() => document.querySelectorAll(".msg.user .imgrid img").length);
  if (imgCount < 1) fail("user message does not show the attached image");
  const imgReply = await page.evaluate(() => document.body.textContent);
  if (!imgReply.includes("I can see the image you attached")) fail("image turn not answered");
  ok("image uploaded, rendered in the bubble, and answered");
  await shot(page, "10-image.png");

  console.log("8. camera capture (fake device)");
  let fileChooserPromise = page.waitForEvent("filechooser", { timeout: 12000 }).catch(() => null);
  await page.click("#cameraBtn");
  const camOverlay = await page.evaluate(() => document.getElementById("camera").classList.contains("on"));
  if (!camOverlay) {
    // the overlay may open a moment later once getUserMedia resolves
    await waitFor(page, () => document.getElementById("camera").classList.contains("on"), "camera overlay", 8000);
  }
  const overlayUp = await page.evaluate(() => document.getElementById("camera").classList.contains("on"));
  if (overlayUp) {
    await waitFor(page, () => document.getElementById("camVideo").videoWidth > 0, "fake camera frame", 10000);
    await shot(page, "11a-camera-overlay.png");
    await page.click("#camSnap");
    await waitFor(page, () => document.querySelectorAll("#plates .plate").length === 1, "camera plate", 10000);
    ok("camera captured a frame into an attachment");
  } else {
    // fallback path: a file chooser for <input capture>
    const fc = await fileChooserPromise;
    if (fc) { await fc.setFiles(pngFile); await waitFor(page, () => document.querySelectorAll("#plates .plate").length === 1, "camera fallback plate", 10000); ok("camera fell back to capture input"); }
    else fail("no camera overlay and no capture fallback");
  }
  if (await page.evaluate(() => document.getElementById("camera").classList.contains("on"))) closeCam(page);
  // send the captured image too
  await sendPrompt(page, "Here is the capture");
  await shot(page, "11b-camera-sent.png");

  console.log("9. steering a running turn");
  const beforeSteer = await page.evaluate(() => document.querySelectorAll(".msg.user").length);
  await page.fill("#input", "Show me everything you can render again please");
  await page.keyboard.press("Enter");
  await waitFor(page, n => document.querySelectorAll(".msg.user").length > n, "steer base turn accepted", 30000, beforeSteer);
  await page.fill("#input", "Also add a steer marker");
  await page.keyboard.press("Enter");
  await waitFor(page, idleProbe, "steered turn", 45000);
  await page.waitForTimeout(2500); // a queued steer may be resubmitted as a fresh turn
  await waitFor(page, idleProbe, "turn settled", 45000);
  const scroll = await page.evaluate(() => {
    const c = document.getElementById("chat");
    return { top: c.scrollTop, height: c.scrollHeight, client: c.clientHeight, atBottom: c.scrollHeight - c.scrollTop - c.clientHeight < 120 };
  });
  console.log("  [scroll]", JSON.stringify(scroll));
  const steer = await page.evaluate(() => !!document.querySelector(".msg.steer"));
  const badgeCleared = await page.evaluate(() => !document.querySelector(".badge-queued"));
  if (!steer) {
    const dump = await page.evaluate(() => [...document.querySelectorAll("#chatInner > *")].slice(-12).map(el =>
      el.className + " :: " + (el.textContent || "").trim().replace(/\s+/g, " ").slice(0, 60)));
    console.log("  [steer-debug]");
    dump.forEach(l => console.log("    " + l));
  }
  if (!steer) fail("steer message not rendered");
  if (!badgeCleared) fail("steer queued badge still present after delivery");
  ok("steer queued, rendered, and its queued badge cleared after delivery");
  await shot(page, "12-steer.png");

  console.log("10. search");
  await page.click("#tbSearch");
  await page.fill("#searchInput", "showcase");
  await new Promise(r => setTimeout(r, 200));
  const found = await page.evaluate(() => document.querySelectorAll("mark.srch").length);
  if (found < 1) fail("search found no matches for 'showcase'");
  ok(`search found ${found} matches`);
  await shot(page, "13-search.png");
  await page.click("#searchClose");

  console.log("11. sidebar, sessions, slash palette");
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar open");
  await page.waitForTimeout(350); // let the drawer transition settle
  await shot(page, "14-sidebar.png");
  const sideText = await page.evaluate(() => document.getElementById("sideList").textContent);
  if (!sideText.length) fail("side list empty");
  await page.mouse.click(382, 420); // tap the visible sliver of the backdrop
  await waitFor(page, () => !document.getElementById("app").classList.contains("side-open"), "sidebar closes");
  await page.click("#input");
  await page.fill("#input", "/");
  await waitFor(page, () => document.getElementById("palette").classList.contains("on"), "slash palette");
  await shot(page, "15-palette.png");
  await page.keyboard.press("Escape");
  await page.fill("#input", "/new from palette");
  await page.waitForTimeout(100);
  await page.keyboard.press("Enter");
  await waitFor(page, () => document.querySelectorAll(".side-item").length >= 2, "second session in list", 10000);
  ok("new session via /new palette command");
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar open 2");
  await page.waitForTimeout(350);
  await shot(page, "16-sessions.png");

  console.log("12. token persistence (reload)");
  await page.reload({ waitUntil: "domcontentloaded" });
  await waitFor(page, () => document.getElementById("app").classList.contains("on") && document.getElementById("auth").style.display === "none", "auto-connect after reload", 15000);
  const stillThere = await page.evaluate(() => document.querySelectorAll(".side-item").length >= 2);
  if (!stillThere) fail("sessions not visible after reload");
  ok("token persisted; auto-connected after reload");
  await shot(page, "17-reload.png");

  console.log("13. desktop layout");
  const desktop = await browser.newContext({ viewport: { width: 1360, height: 900 }, deviceScaleFactor: 2 });
  const dpage = await desktop.newPage();
  dpage.on("pageerror", e => pageErrors.push("desktop: " + String(e)));
  await dpage.goto(server.url, { waitUntil: "domcontentloaded" });
  if (await dpage.evaluate(() => document.getElementById("auth").style.display !== "none")) {
    await dpage.fill("#authToken", "e2e-token");
    await dpage.click("#authGo");
  }
  await waitFor(dpage, () => document.getElementById("app").classList.contains("on") && document.getElementById("tbPhase").className === "idle", "desktop connect", 15000);
  await dpage.waitForTimeout(400);
  await dpage.screenshot({ path: path.join(shotsDir, "18-desktop.png") });
  screenshots.push(path.join(shotsDir, "18-desktop.png"));
  console.log("  shot: 18-desktop.png");
  const desktopSidebar = await dpage.evaluate(() => getComputedStyle(document.getElementById("sidebar")).position);
  if (desktopSidebar !== "static") fail("desktop sidebar should be static, got " + desktopSidebar);
  ok("desktop layout: fixed sidebar");
  await desktop.close();

  console.log("14. ISSUES regressions: code safety and renderer fidelity (#1, #18, #20)");
  const xss = await mainEval(`(() => {
    const out = window.__rope.highlight("<IMG SRC=x ONERROR=\\"document.documentElement.dataset.ropeXss='1'\\">", "html");
    return {
      rawTag: /<img/i.test(out),
      escaped: out.includes("&lt;IMG"),
      ran: document.documentElement.dataset.ropeXss === "1",
    };
  })()`);
  if (xss.rawTag || !xss.escaped || xss.ran) fail("fenced-code XSS probe: " + JSON.stringify(xss));
  await sendPrompt(page, "Code fence probe\n```html\n<IMG SRC=x ONERROR=\"document.documentElement.dataset.ropeXss='1'\">\n<!-- visible comment -->\n<!DOCTYPE html>\n```");
  const xssDom = await page.evaluate(() => {
    const codes = [...document.querySelectorAll(".msg.user pre code")];
    const last = codes[codes.length - 1];
    return {
      ran: document.documentElement.dataset.ropeXss === "1",
      injected: !!document.querySelector(".msg.user pre code img"),
      text: last ? last.textContent : "",
    };
  });
  if (xssDom.ran || xssDom.injected) fail("in-DOM fenced-code probe executed or injected markup: " + JSON.stringify(xssDom));
  if (!xssDom.text.includes("<IMG SRC=x ONERROR=") || !xssDom.text.includes("<!-- visible comment -->") || !xssDom.text.includes("<!DOCTYPE html>"))
    fail("fenced code text not preserved literally: " + JSON.stringify(xssDom.text.slice(0, 120)));
  ok("fenced code stays inert and literal");
  const inlineOut = await mainEval(`window.__rope.inline("Use \`**literal stars**\` and \`a ~b~ c\` plus [x](https://e.com) outside code")`);
  if (!inlineOut.includes("<code>**literal stars**</code>")) fail("inline code lost literal asterisks: " + inlineOut);
  if (!inlineOut.includes("<code>a ~b~ c</code>")) fail("inline code lost literal tildes: " + inlineOut);
  if (!inlineOut.includes('<a href="https://e.com"')) fail("links outside code no longer rendered: " + inlineOut);
  ok("inline code spans stay literal, formatting outside still works");
  // Exercise the actual chat sink as well as the standalone renderer suite.
  // Attribute assertions must pass even though CSP also blocks execution.
  const markdownAttack = "[x](https://**https://a/onmouseover=window.__ropeMarkdownXss=1//**)";
  await sendPrompt(page, markdownAttack);
  const attackBubble = page.locator(".msg.user .bubble").last();
  const injectedHandlers = await attackBubble.evaluate(el =>
    [...el.querySelectorAll("*")].flatMap(node => [...node.attributes])
      .filter(attr => /^on/i.test(attr.name)).map(attr => attr.name));
  if (injectedHandlers.length) fail("Markdown introduced event handlers: " + injectedHandlers.join(", "));
  await attackBubble.locator("a").hover();
  if (await mainEval("window.__ropeMarkdownXss === 1")) fail("Markdown XSS executed");
  ok("crafted Markdown stays inert in the actual chat DOM");
  const ages = await mainEval(`(() => {
    const now = 1789643144881; // millisecond epoch reference
    const R = window.__rope;
    return {
      justNow: R.relTimeAt(now, now - 25 * 1000),
      m7: R.relTimeAt(now, 1789642715493),
      m2: R.relTimeAt(now, now - 120 * 1000),
      h2: R.relTimeAt(now, now - 7200 * 1000),
      d2: R.relTimeAt(now, now - 172800 * 1000),
    };
  })()`);
  const wantAges = { justNow: "just now", m7: "7m ago", m2: "2m ago", h2: "2h ago", d2: "2d ago" };
  for (const [k, want] of Object.entries(wantAges)) {
    if (ages[k] !== want) fail(`relTime(${k}): got "${ages[k]}", want "${want}"`);
  }
  ok("relTime reads millisecond catalog timestamps with correct units");

  console.log("15. ISSUES regressions: tool images, tool diffs, plate states (#16, #17, #21)");
  // Tool images are fetched per session, so give the probe a real uploaded
  // attachment in the current session — a made-up path would 404.
  await attachImage(page, pngFile);
  const probeImage = await uploadedAttachment(page, "test-image.png");
  if (!probeImage) fail("could not resolve the probe attachment upload");
  const toolBlock = await mainEval(`(() => {
    const s = window.__rope.state;
    const srcSession = __a.session;
    const img = { mime_type: "image/png", path: __a.path, width: 40, height: 30 };
    const el = window.__rope.blockEl(srcSession, {
      id: "999", kind: "tool", content: "", model: "", queued: false,
      images: [img],
      tool: { call_id: "c1", name: "view_image", arguments: "{}", output: "viewed " + img.path, diff: "+ line one\\n- line two", status: "done" },
      timer: { running: false, elapsed_ms: 120 },
    });
    const text = el.textContent;
    return {
      imgs: el.querySelectorAll(".imgrid img").length,
      diff: text.includes("+ line one") && text.includes("- line two"),
    };
  })()`, probeImage);
  await mainEval(`(() => {
    const R = window.__rope;
    R.attachments = [];
    R.renderPlates();
  })()`);
  if (toolBlock.imgs < 1) fail("tool block does not render its published images: " + JSON.stringify(toolBlock));
  if (!toolBlock.diff) fail("tool block does not show its stored diff: " + JSON.stringify(toolBlock));
  ok("tool blocks render published images and diffs");
  const plates = await mainEval(`(() => {
    const R = window.__rope;
    const f = new File([new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10])], "probe.png", { type: "image/png" });
    const a = { id: "probe-plate", file: f, path: null, pathSession: null, status: "idle", preview: null };
    R.attachments = R.attachments.concat([a]);
    const states = {};
    R.renderPlates();
    states.idle = document.querySelectorAll("#plates .spin").length;
    a.status = "uploading"; R.renderPlates();
    states.uploading = document.querySelectorAll("#plates .spin").length;
    a.status = "done"; a.path = "img/probe.png"; a.pathSession = "sess-probe"; R.renderPlates();
    states.done = document.querySelectorAll("#plates .spin").length;
    a.status = "error"; R.renderPlates();
    states.error = { spin: document.querySelectorAll("#plates .spin").length, err: document.querySelectorAll("#plates .err").length };
    // No revokeObjectURL here: the img may still be mid-load on the truncated
    // PNG, and revoking races into a console net::ERR_FILE_NOT_FOUND. The
    // page is torn down at suite end anyway.
    R.attachments = R.attachments.filter(x => x.id !== "probe-plate");
    R.renderPlates();
    return states;
  })()`);
  if (plates.idle !== 0 || plates.uploading !== 1 || plates.done !== 0)
    fail("plate spinner does not track the transfer: " + JSON.stringify(plates));
  if (plates.error.spin !== 0 || plates.error.err !== 1) fail("plate error state wrong: " + JSON.stringify(plates.error));
  ok("plate spinner only during transfer; error shown without spin");

  console.log("16. ISSUES regressions: search edit and close (#14, #19)");
  // The "rope" occurrences live in the original showcase conversation — the
  // oldest session, which is the last sidebar row (catalog is newest-first).
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar to showcase session");
  const searchSession = await page.evaluate(() => {
    const items = [...document.querySelectorAll(".side-item")];
    const last = items[items.length - 1];
    if (last) last.click();
    return last ? last.dataset.session : null;
  });
  await waitForMain(`window.__rope.state.selected === __a && !!window.__rope.state.sessions.get(__a)`, "showcase session selected", 15000, searchSession);
  await page.click("#tbSearch");
  await page.fill("#searchInput", "rope");
  await new Promise(r => setTimeout(r, 250));
  const c1 = await page.evaluate(() => document.querySelectorAll("mark.srch").length);
  if (c1 < 2) fail(`search 'rope' should find several matches, got ${c1}`);
  await page.keyboard.press("End");
  await page.keyboard.press("Backspace");
  await new Promise(r => setTimeout(r, 250));
  const c2 = await page.evaluate(() => document.querySelectorAll("mark.srch").length);
  await page.keyboard.type("e");
  await new Promise(r => setTimeout(r, 250));
  const c3 = await page.evaluate(() => document.querySelectorAll("mark.srch").length);
  if (c3 !== c1) fail(`editing the query changed the match count: rope=${c1} rop=${c2} rope=${c3}`);
  ok(`search survives editing the query (${c1} matches both times)`);
  await page.click("#searchClose");
  const closed = await page.evaluate(() => ({
    marks: document.querySelectorAll("mark.srch").length,
    field: document.getElementById("searchInput").value,
    count: document.getElementById("searchCount").textContent,
  }));
  if (closed.marks !== 0 || closed.field !== "" || closed.count !== "0/0")
    fail("closing search left stale state: " + JSON.stringify(closed));
  await page.click("#tbSearch");
  const reopened = await page.evaluate(() => ({
    field: document.getElementById("searchInput").value,
    count: document.getElementById("searchCount").textContent,
  }));
  if (reopened.field !== "" || reopened.count !== "0/0") fail("reopened search not clean: " + JSON.stringify(reopened));
  ok("closing search clears field, marks, and count; reopen is clean");
  await page.click("#searchClose"); // hide the bar for the rest of the run
  await waitFor(page, () => !document.getElementById("searchbar").classList.contains("on"), "search bar hidden");

  console.log("17. ISSUES regressions: plan sheet no duplication + live updates (#12, #13)");
  await page.click("#chipPlan");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "plan sheet reopen");
  const planRows1 = await page.evaluate(() => document.querySelectorAll("#sheetBody .plan-row").length);
  if (planRows1 !== 3) fail(`plan sheet should have 3 rows, got ${planRows1}`);
  await page.click("#sheetX");
  await waitFor(page, () => !document.getElementById("sheetWrap").classList.contains("on"), "sheet closed after plan");
  await page.click("#chipGit");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "git sheet between plans");
  await page.click("#sheetX");
  await waitFor(page, () => !document.getElementById("sheetWrap").classList.contains("on"), "sheet closed after git");
  await page.click("#chipPlan");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "plan sheet third opening");
  const planAgain = await page.evaluate(() => ({
    rows: document.querySelectorAll("#sheetBody .plan-row").length,
    hasGit: document.getElementById("sheetBody").textContent.includes("notes.md"),
  }));
  if (planAgain.rows !== 3 || planAgain.hasGit) fail("plan sheet accumulated content: " + JSON.stringify(planAgain));
  ok("plan sheet content is exact on repeated and interleaved openings");
  await mainEval(`(() => {
    const s = window.__rope.state;
    s.sessions.get(s.selected).plan = {
      explanation: "live update",
      plan: [
        { step: "step one", status: "completed" },
        { step: "step two", status: "in_progress" },
        { step: "step three", status: "pending" },
        { step: "step four", status: "pending" },
      ],
    };
    window.__rope.renderAll();
  })()`);
  await new Promise(r => setTimeout(r, 200));
  const planLive = await page.evaluate(() => ({
    rows: document.querySelectorAll("#sheetBody .plan-row").length,
    text: document.getElementById("sheetBody").textContent,
  }));
  if (planLive.rows !== 4 || !planLive.text.includes("live update"))
    fail("open plan sheet did not refresh live: " + JSON.stringify({ rows: planLive.rows }));
  ok("open plan sheet follows live plan updates without duplication");
  await mainEval(`(() => {
    const s = window.__rope.state;
    s.sessions.get(s.selected).plan = {
      explanation: "Validation pass",
      plan: [
        { step: "Build the mobile-first web UI", status: "completed" },
        { step: "Wire image upload and camera capture", status: "in_progress" },
        { step: "Run headless e2e validation", status: "pending" },
      ],
    };
    window.__rope.renderAll();
  })()`);
  await page.click("#sheetX");
  await waitFor(page, () => !document.getElementById("sheetWrap").classList.contains("on"), "sheet closed after live plan");

  console.log("18. ISSUES regression: send button runs slash commands (#7)");
  const sessionsBeforeSlash = await page.evaluate(() => document.querySelectorAll(".side-item").length);
  await page.click("#input");
  await page.fill("#input", "/new via button");
  await new Promise(r => setTimeout(r, 150));
  await page.click("#sendBtn");
  await waitFor(page, n => document.querySelectorAll(".side-item").length > n, "session created by send button", 15000, sessionsBeforeSlash);
  const slashLeak = await page.evaluate(() =>
    [...document.querySelectorAll(".msg.user")].some(el => el.textContent.includes("/new via button")));
  if (slashLeak) fail("slash command text was sent to the model via the button");
  if (await page.evaluate(() => document.getElementById("input").value) !== "") fail("input not cleared after button slash");
  ok("send button dispatches slash commands like Enter");

  console.log("19. ISSUES regressions: steer by button, cancel by Escape from composer (#6, #8)");
  // The chat DOM lags state changes by a frame; make sure it shows the fresh
  // (empty) session before counting user messages against a baseline.
  await waitForMain(`window.__rope.chatSession() === window.__rope.state.selected`, "chat shows the new session", 15000);
  const usersBeforeSteer = await page.evaluate(() => document.querySelectorAll(".msg.user").length);
  await page.fill("#input", "Button steer base turn");
  await page.keyboard.press("Enter");
  await waitFor(page, n => document.querySelectorAll(".msg.user").length > n, "button steer base accepted", 30000, usersBeforeSteer);
  // The turn window is short; sample the main-world state tightly instead of
  // relying on the 200ms poll cadence.
  let running = false;
  const runStart = Date.now();
  const runDeadline = runStart + 8000;
  let lastSample = "";
  while (Date.now() < runDeadline && !running) {
    const sample = await mainEval(`(() => {
      const s = window.__rope.state; const snap = s.sessions.get(s.selected);
      const st = snap?.state;
      return st ? (st.phase + "/" + (st.turn_id || "-")) : "nosnap";
    })()`);
    if (sample !== lastSample) { console.log("  [t+" + (Date.now() - runStart) + "ms]", sample); lastSample = sample; }
    running = sample.includes("/") && !sample.endsWith("/-");
    if (!running) await new Promise(t => setTimeout(t, 30));
  }
  if (!running) {
    const dbg = await mainEval(`(() => {
      const s = window.__rope.state; const snap = s.sessions.get(s.selected);
      return { selected: s.selected, phase: snap?.state?.phase, turn: snap?.state?.turn_id, kinds: snap?.blocks.map(b => b.kind) };
    })()`);
    fail("button steer base turn not running: " + JSON.stringify(dbg));
  }
  const cancelVisible = await mainEval(`!document.getElementById("cancelBtn").hidden`);
  if (!cancelVisible) fail("cancel button not visible while the turn is running");
  ok("cancel button appears alongside the send button while running");
  await page.fill("#input", "Steer from the button");
  await page.click("#sendBtn");
  await waitForMain(`document.querySelector(".msg.steer") !== null && !!window.__rope.state.sessions.get(window.__rope.state.selected)?.state?.turn_id`, "steer queued while running", 10000);
  ok("button sends a steer instead of cancelling");
  await page.click("#input");
  await page.keyboard.press("Escape");
  await waitFor(page, idleProbe, "turn cancelled by Escape while composer focused", 30000);
  const escaped = await mainEval(`document.body.textContent.toLowerCase().includes("cancelled by user")`);
  if (!escaped) fail("Escape from focused composer did not cancel the turn");
  ok("Escape cancels the turn even with the composer focused");
  await page.waitForTimeout(2500); // queued steer may be resubmitted as a fresh turn
  await waitFor(page, idleProbe, "settled after cancel", 45000);

  console.log("20. ISSUES regression: upload keeps the original send destination (#4)");
  const widePng = path.join(shotsDir, "test-image-wide.png");
  const narrowPng = path.join(shotsDir, "test-image-narrow.png");
  fs.writeFileSync(widePng, makePng(200, 140));
  fs.writeFileSync(narrowPng, makePng(90, 60));
  const uploadRoute = /\/api\/sessions\/[^/]+\/attachments(?:\?.*)?$/;
  await page.route(uploadRoute, route => {
    if (route.request().method() === "POST") setTimeout(() => route.continue(), 2500);
    else route.continue();
  });
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar for upload send");
  await page.click("#newChat");
  await waitFor(page, () => !document.getElementById("app").classList.contains("side-open"), "upload send session");
  const uploadSession = await mainEval("window.__rope.state.selected");
  await attachImage(page, widePng);
  await page.fill("#input", "Upload switch test");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(400);
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar mid-upload");
  const switchedTo = await page.evaluate(a2 => {
    const items = [...document.querySelectorAll(".side-item")];
    const target = items.find(el => el.dataset.session && el.dataset.session !== a2);
    if (target) { target.click(); return target.dataset.session; }
    return null;
  }, uploadSession);
  if (!switchedTo) fail("no second session available for the mid-upload switch");
  await waitForMain(`window.__rope.state.selected === __a && !!window.__rope.state.sessions.get(__a)`, "switched during upload", 15000, switchedTo);
  await page.waitForTimeout(3500); // let the delayed upload and the captured-destination send finish
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar back to upload session");
  await page.evaluate(name => {
    document.querySelector(`.side-item[data-session="${name}"]`)?.click();
  }, uploadSession);
  await waitForMain(`window.__rope.state.selected === __a && (window.__rope.state.sessions.get(__a)?.blocks.some(b => b.kind === "user" && b.content === "Upload switch test") ?? false)`,
    "delayed send delivered to the original session", 30000, uploadSession);
  const uploadResult = await mainEval(`(() => {
    const snap = window.__rope.state.sessions.get(__a);
    const msg = snap.blocks.find(b => b.kind === "user" && b.content === "Upload switch test");
    return { imgs: msg ? msg.images.length : -1, phase: snap.state.phase };
  })()`, uploadSession);
  if (uploadResult.imgs !== 1) fail("upload-switch message did not carry its image: " + JSON.stringify(uploadResult));
  const leak = await mainEval(`(() => {
    const snap = window.__rope.state.sessions.get(__a);
    return snap ? snap.blocks.some(b => b.content === "Upload switch test") : false;
  })()`, switchedTo);
  if (leak) fail("upload-switch message leaked into the session switched to mid-upload");
  const draft = await page.evaluate(() => document.getElementById("input").value);
  if (draft !== "Upload switch test") fail("draft in the switched-to session was not preserved: " + JSON.stringify(draft));
  ok("delayed upload sent to the original session; other draft intact");
  await mainEval(`(() => {
    const R = window.__rope;
    R.attachments = [];
    R.renderPlates();
  })()`);
  await page.unroute(uploadRoute);
  await page.fill("#input", "");

  console.log("21. ISSUES regression: sessions keep their own images (#3)");
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar for image session A");
  await page.click("#newChat");
  await waitFor(page, () => !document.getElementById("app").classList.contains("side-open"), "image session A");
  const imgA = await mainEval("window.__rope.state.selected");
  await attachImage(page, widePng);
  await page.fill("#input", "Image check identical prompt");
  await page.keyboard.press("Enter");
  await waitFor(page, idleProbe, "image session A turn", 30000);
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar for image session B");
  await page.click("#newChat");
  await waitFor(page, () => !document.getElementById("app").classList.contains("side-open"), "image session B");
  const imgB = await mainEval("window.__rope.state.selected");
  await attachImage(page, narrowPng);
  await page.fill("#input", "Image check identical prompt");
  await page.keyboard.press("Enter");
  await waitFor(page, idleProbe, "image session B turn", 30000);
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar back to image session A");
  await page.evaluate(name => {
    document.querySelector(`.side-item[data-session="${name}"]`)?.click();
  }, imgA);
  await waitForMain(`window.__rope.state.selected === __a && (window.__rope.state.sessions.get(__a)?.blocks.some(b => b.kind === "user") ?? false)`,
    "image session A selected", 15000, imgA);
  await page.waitForTimeout(400); // let the transcript rebuild settle
  await waitForMain(`window.__rope.chatSession() === window.__rope.state.selected`, "chat shows session A", 15000);
  await waitFor(page, () => {
    const i = document.querySelector(".msg.user .imgrid img");
    // The placeholder is a 1x1 gif; require the real blob image.
    return i && i.src.startsWith("blob:") && i.complete && i.naturalWidth > 1;
  }, "session A image loaded", 15000);
  const aDump = await mainEval(`(() => {
    const s = window.__rope.state;
    const snap = s.sessions.get(s.selected);
    return {
      selected: s.selected,
      imgMeta: snap.blocks.filter(b => b.kind === "user").flatMap(b => b.images.map(i => i.width + "@" + i.path)),
      dom: [...document.querySelectorAll(".msg.user .imgrid img")].map(i => ({ src: i.src.slice(0, 30), w: i.naturalWidth })),
      cache: window.__rope.imgCache(),
    };
  })()`);
  console.log("  [imgA]", JSON.stringify(aDump));
  const widthA = await page.evaluate(() => document.querySelector(".msg.user .imgrid img").naturalWidth);
  if (widthA !== 200) fail(`session A shows the wrong image (width ${widthA}, want 200)`);
  else ok("session A shows its own 200px image after switching back");
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar to image session B");
  await page.evaluate(name => {
    document.querySelector(`.side-item[data-session="${name}"]`)?.click();
  }, imgB);
  await waitForMain(`window.__rope.state.selected === __a && (window.__rope.state.sessions.get(__a)?.blocks.some(b => b.kind === "user") ?? false)`,
    "image session B selected", 15000, imgB);
  await waitForMain(`window.__rope.chatSession() === window.__rope.state.selected`, "chat shows session B", 15000);
  await waitFor(page, () => {
    const i = document.querySelector(".msg.user .imgrid img");
    return i && i.src.startsWith("blob:") && i.complete && i.naturalWidth > 1;
  }, "session B image loaded", 15000);
  const bDump = await mainEval(`(() => {
    const s = window.__rope.state;
    const snap = s.sessions.get(s.selected);
    return {
      selected: s.selected,
      imgMeta: snap.blocks.filter(b => b.kind === "user").flatMap(b => b.images.map(i => i.width + "@" + i.path)),
      dom: [...document.querySelectorAll(".msg.user .imgrid img")].map(i => ({ src: i.src.slice(0, 30), w: i.naturalWidth })),
      cache: window.__rope.imgCache(),
    };
  })()`);
  console.log("  [imgB]", JSON.stringify(bDump));
  const widthB = await page.evaluate(() => document.querySelector(".msg.user .imgrid img").naturalWidth);
  if (widthB !== 90) fail(`session B shows the wrong image (width ${widthB}, want 90)`);
  ok("session B shows its own 90px image");

  console.log("22. ISSUES regression: reload keeps mutations working (#2)");
  await page.reload({ waitUntil: "domcontentloaded" });
  await waitFor(page, () =>
    document.getElementById("app").classList.contains("on") &&
    document.getElementById("auth").style.display === "none" &&
    document.body.dataset.snapshot === "1" &&
    document.body.dataset.phase === "idle", "reconnected with snapshot after reload", 20000);
  const usersBeforeReloadSend = await page.evaluate(() => document.querySelectorAll(".msg.user").length);
  await page.fill("#input", "A fresh action after reload");
  await page.keyboard.press("Enter");
  await waitFor(page, n => document.querySelectorAll(".msg.user").length > n, "post-reload message accepted", 30000, usersBeforeReloadSend);
  await waitFor(page, idleProbe, "post-reload turn finished");
  ok("reloaded page accepts new mutations (fresh per-load identity)");

  console.log("23. ISSUES regression: a second tab sends too (#2)");
  const tab2 = await context.newPage();
  tab2.on("pageerror", e => pageErrors.push("tab2: " + String(e)));
  await tab2.goto(server.url, { waitUntil: "domcontentloaded" });
  await waitFor(tab2, () =>
    document.getElementById("app").classList.contains("on") &&
    document.getElementById("auth").style.display === "none" &&
    document.body.dataset.snapshot === "1", "second tab auto-connected", 20000);
  const usersBeforeTab2 = await tab2.evaluate(() => document.querySelectorAll(".msg.user").length);
  await tab2.fill("#input", "Hello from the second tab");
  await tab2.keyboard.press("Enter");
  await waitFor(tab2, n => document.querySelectorAll(".msg.user").length > n, "second-tab message accepted", 30000, usersBeforeTab2);
  await waitFor(tab2, idleProbe, "second-tab turn finished");
  ok("second tab in the same browser profile accepts mutations");
  await tab2.close();

  console.log("24. ISSUES regression: git file diff opens on click (#17)");
  await page.click("#chipGit");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "git sheet for diff");
  const clicked = await page.evaluate(() => {
    const row = [...document.querySelectorAll(".git-row")].find(el => el.textContent.includes("notes.md"));
    if (row) { row.click(); return true; }
    return false;
  });
  if (!clicked) fail("git row for notes.md not found");
  await waitFor(page, () => {
    const body = document.getElementById("sheetBody");
    return body.querySelector("pre") && body.textContent.includes("ship the web UI");
  }, "file diff rendered", 15000);
  const diffTitle = await page.evaluate(() => document.getElementById("sheetTitle").textContent);
  if (!diffTitle.includes("notes.md")) fail("diff sheet title does not name the file: " + diffTitle);
  await shot(page, "19-git-diff.png");
  await page.click("#sheetX");
  await waitFor(page, () => !document.getElementById("sheetWrap").classList.contains("on"), "sheet closed after diff");
  ok("git row opens the per-file diff");

  console.log("25. ISSUES regressions: narrow viewport header/strip/palette (#10, #11)");
  const small = await browser.newContext({ viewport: { width: 320, height: 568 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true });
  const spage = await small.newPage();
  spage.on("pageerror", e => pageErrors.push("narrow: " + String(e)));
  await spage.goto(server.url, { waitUntil: "domcontentloaded" });
  if (await spage.evaluate(() => document.getElementById("auth").style.display !== "none")) {
    await spage.fill("#authToken", "e2e-token");
    await spage.click("#authGo");
  }
  await waitFor(spage, () => document.getElementById("app").classList.contains("on"), "narrow page connected", 20000);
  await spage.click("#tbMenu");
  await waitFor(spage, () => document.getElementById("app").classList.contains("side-open"), "narrow sidebar");
  await spage.click("#newChat");
  await waitFor(spage, () => !document.getElementById("app").classList.contains("side-open"), "narrow new chat");
  await sendPrompt(spage, "Narrow viewport check");
  const layout = await spage.evaluate(() => {
    const de = document.documentElement;
    const chips = [...document.querySelectorAll("#topbar .chip")].map(c => c.getBoundingClientRect().right);
    const title = document.getElementById("tbName").getBoundingClientRect();
    return {
      overflow: de.scrollWidth - de.clientWidth,
      clientW: de.clientWidth,
      chipMaxRight: chips.length ? Math.max(...chips) : 0,
      titleWidth: title.width,
      stripRight: document.getElementById("strip").getBoundingClientRect().right,
      gaugeW: document.getElementById("ctxBar").getBoundingClientRect().width,
      gaugeFill: (() => {
        const r = document.getElementById("ctxFill").getBoundingClientRect();
        return { w: r.width, h: r.height };
      })(),
    };
  });
  if (layout.overflow > 1) fail(`page overflows horizontally at 320px by ${layout.overflow}px`);
  if (layout.chipMaxRight > layout.clientW + 1) fail(`topbar chips reach x=${layout.chipMaxRight.toFixed(0)} at 320px`);
  if (layout.titleWidth < 80) fail(`session title squeezed to ${layout.titleWidth.toFixed(0)}px at 320px`);
  if (layout.stripRight > layout.clientW + 1) fail(`status strip reaches x=${layout.stripRight.toFixed(0)} at 320px`);
  // The context gauge is a flex item in a single-line strip: it must keep a
  // readable track, and its fill must be a box that actually paints.
  if (layout.gaugeW < 32) fail(`context gauge squeezed to ${layout.gaugeW.toFixed(0)}px at 320px`);
  if (layout.gaugeFill.h < 4) fail(`context gauge fill is ${layout.gaugeFill.h.toFixed(1)}px tall at 320px`);
  if (layout.gaugeFill.w <= 0) fail("context gauge shows no fill at 320px although the conversation has tokens");
  const stripLayout = await spage.evaluate(() => {
    const strip = document.getElementById("strip");
    return { height: strip.getBoundingClientRect().height, modelHidden: getComputedStyle(document.getElementById("stripModel")).display === "none", hintHidden: document.getElementById("compHint").hidden };
  });
  if (!stripLayout.modelHidden) fail("status strip still shows the duplicated model segment at 320px");
  if (stripLayout.height > 30) fail(`status strip is ${stripLayout.height.toFixed(0)}px tall at 320px (expected one line)`);
  if (!stripLayout.hintHidden) fail("empty composer hint line is not collapsed while idle");
  await spage.click("#input");
  await spage.fill("#input", "/");
  await waitFor(spage, () => document.getElementById("palette").classList.contains("on"), "narrow palette");
  const pal = await spage.evaluate(() => {
    const r = document.getElementById("palette").getBoundingClientRect();
    return { top: r.top, bottom: r.bottom, scrollable: document.getElementById("palette").scrollHeight > document.getElementById("palette").clientHeight };
  });
  if (pal.top < 0) fail(`slash palette starts above the viewport at 320x568 (top=${pal.top.toFixed(0)})`);
  if (pal.bottom > 569) fail(`slash palette extends below the viewport (bottom=${pal.bottom.toFixed(0)})`);
  if (!pal.scrollable) fail("slash palette is not scrollable at 320x568");
  await spage.screenshot({ path: path.join(shotsDir, "20-narrow.png") });
  screenshots.push(path.join(shotsDir, "20-narrow.png"));
  ok("narrow viewport: header/strip fit, palette stays in view and scrolls");
  await small.close();

  console.log("26. send_file: inline image + downloadable file tile");
  await sendPrompt(page, "rope-e2e-send-file");
  await waitFor(page, () => {
    const tools = [...document.querySelectorAll("details.sec.tool")].filter(t => t.textContent.includes("send_file"));
    if (tools.length < 2) return false;
    const img = tools[0].parentElement.querySelector(".imgrid img");
    return !!img && img.complete && img.naturalWidth >= 1 && !!tools[1].parentElement.querySelector(".filetile");
  }, "both send_file blocks rendered (image inline, tile present)");
  const fileDom = await page.evaluate(() => {
    const tools = [...document.querySelectorAll("details.sec.tool")].filter(t => t.textContent.includes("send_file"));
    const [imgTool, tileTool] = tools;
    const img = imgTool.parentElement.querySelector(".imgrid img");
    const tile = tileTool.parentElement.querySelector(".filetile");
    return {
      outside: [img, tile].every(el => el && !el.closest("details") && el.checkVisibility()),
      collapsed: tools.every(t => !t.open),
      img: img ? { complete: img.complete, width: img.naturalWidth, src: img.currentSrc.slice(0, 20) } : null,
      tile: tile ? { name: tile.querySelector(".fname").textContent, size: tile.querySelector(".fsize").textContent } : null,
    };
  });
  if (!fileDom.outside || !fileDom.collapsed) fail("sent files must be visible outside collapsed tools");
  if (!fileDom.img || !fileDom.img.complete || fileDom.img.width < 1) fail("send_file image not rendered inline: " + JSON.stringify(fileDom.img));
  if (!fileDom.tile || fileDom.tile.name !== "notes.md") fail("send_file tile missing or wrong name: " + JSON.stringify(fileDom.tile));
  // Tool output is withheld while collapsed; expand and wait for the reveal.
  await page.evaluate(() => document.querySelectorAll("details.sec.tool").forEach(t => (t.open = true)));
  const outputs = await waitFor(page, () => {
    const outs = [...document.querySelectorAll("details.sec.tool")]
      .filter(t => t.textContent.includes("send_file"))
      .map(t => t.querySelector(".toolout")?.textContent || "");
    return outs.length >= 2 && outs.every(o => o.includes("sent "));
  }, "send_file tool outputs revealed on first expand");
  if (!outputs) {
    const dbg = await mainEval(`(() => {
      const s = window.__rope.state;
      const snap = s.sessions.get(s.selected);
      return {
        selected: s.selected,
        tools: snap.blocks.filter(b => b.kind === "tool").map(b => ({
          id: b.id, redacted: !!b.tool.redacted, out: (b.tool.output || "").slice(0, 40), revealing: !!b._revealing,
        })),
        dom: [...document.querySelectorAll("details.sec.tool")].map(t => ({
          open: t.open, out: t.querySelector(".toolout")?.textContent?.slice(0, 40) || null,
          body: t.querySelector(".body")?.textContent?.slice(0, 60) || null,
        })),
      };
    })()`);
    console.log("  [reveal-debug]", JSON.stringify(dbg));
    fail("send_file tool output missing after reveal");
  }
  await shot(page, "21-send-file.png");
  expectOneFile401 = true;
  const unauth = await page.evaluate(async () => (await fetch(`/api/sessions/${encodeURIComponent(document.querySelector(".side-item.on").dataset.session)}/files/unknown`)).status);
  if (unauth !== 401) fail("unauthenticated file request not rejected (got " + unauth + ")");
  const [download] = await Promise.all([
    page.waitForEvent("download", { timeout: 10000 }),
    page.click(".filetile"),
  ]);
  if (!download.suggestedFilename().endsWith("notes.md")) fail("download suggested filename: " + download.suggestedFilename());
  const downloaded = fs.readFileSync(await download.path(), "utf8");
  if (!downloaded.includes("rope: a rope for coding")) fail("downloaded file content mismatch: " + downloaded.slice(0, 60));
  ok("send_file: image inline, tile downloads the exact file, endpoint rejects anonymous fetches");
  fs.writeFileSync(path.join(server.project, "report.png"), makePng(3, 2));
  await waitFor(page, idleProbe, "first send_file turn finished");
  await sendPrompt(page, "rope-e2e-send-file");
  await waitFor(page, () => {
    const tools = [...document.querySelectorAll("details.sec.tool")].filter(t => t.textContent.includes("send_file"));
    if (tools.length < 4) return false;
    const images = tools.map(t => t.parentElement.querySelector(".imgrid img")).filter(Boolean);
    return images.length === 2 && images[0].naturalWidth === 1 && images[1].naturalWidth === 3 && images[1].naturalHeight === 2;
  }, "resending a changed image fetches the new version");
  ok("send_file: repeated source path gets a separate image cache entry");
  await page.fill("#input", "/tools off");
  await page.keyboard.press("Enter");
  await waitFor(page, () => !document.querySelector("details.sec.tool") &&
    [...document.querySelectorAll(".msg.tool > .imgrid img, .msg.tool > .filetile")].filter(el => el.checkVisibility()).length === 4,
    "sent files stay visible when tools are hidden");
  await page.reload();
  await waitFor(page, idleProbe, "file conversation restored");
  await waitFor(page, () => !document.querySelector("details.sec.tool") &&
    [...document.querySelectorAll(".msg.tool > .imgrid img, .msg.tool > .filetile")].filter(el => el.checkVisibility()).length === 4,
    "sent files stay visible after reload with tools hidden");
  ok("send_file: files remain visible with tools hidden, including after reload");

  console.log("27. model switching from the model sheet");
  await page.click("#chipModel");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "model sheet");
  const modelRows = await page.evaluate(() => [...document.querySelectorAll("#modelList .srow .n")].map(e => e.textContent));
  if (!modelRows.includes("mock-vision") || !modelRows.includes("mock-mini")) fail("model sheet missing models: " + JSON.stringify(modelRows));
  const currentBadge = await page.evaluate(() =>
    [...document.querySelectorAll("#modelList .srow")]
      .find(r => r.querySelector(".n").textContent === "mock-vision")?.textContent.includes("current") === true);
  if (!currentBadge) fail("current model not badged in the model sheet");
  await page.evaluate(() => {
    const row = [...document.querySelectorAll("#modelList .srow")].find(r => r.querySelector(".n").textContent === "mock-mini");
    if (row) row.click();
  });
  await waitForMain(`window.__rope.state.sessions.get(window.__rope.state.selected)?.state?.model === "mock-mini"`,
    "session state switched to mock-mini", 10000);
  await waitFor(page, () => document.getElementById("chipModelText").textContent === "mock-mini", "model chip rendered after switch", 10000);
  const chipAfter = await page.evaluate(() => document.getElementById("chipModelText").textContent);
  const sheetClosed = await page.evaluate(() => !document.getElementById("sheetWrap").classList.contains("on"));
  if (chipAfter !== "mock-mini") fail("model chip does not follow the switch: " + chipAfter);
  if (!sheetClosed) fail("model sheet did not close after switching");
  await page.click("#chipModel");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "model sheet again");
  await page.evaluate(() => {
    const row = [...document.querySelectorAll("#modelList .srow")].find(r => r.querySelector(".n").textContent === "mock-vision");
    if (row) row.click();
  });
  await waitForMain(`window.__rope.state.sessions.get(window.__rope.state.selected)?.state?.model === "mock-vision"`,
    "switched back to mock-vision", 10000);
  ok("model switch updates the session state and the chip, and closes the sheet");
  // Reasoning effort: the section leads the sheet and switches the state.
  await page.click("#chipModel");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "model sheet for reasoning");
  const effortHead = await page.evaluate(() =>
    (document.getElementById("sheetBody").firstElementChild?.textContent || "").includes("Reasoning effort"));
  if (!effortHead) fail("reasoning effort section does not lead the model sheet");
  await page.evaluate(() => {
    const row = [...document.querySelectorAll("#sheetBody .srow")].find(r => r.querySelector(".n")?.textContent.trim() === "low");
    if (row) row.click();
  });
  await waitForMain(`window.__rope.state.sessions.get(window.__rope.state.selected)?.state?.reasoning_effort === "low"`,
    "reasoning effort switched to low", 10000);
  await waitFor(page, () => document.getElementById("stripModel").textContent.endsWith("· low"),
    "status strip shows the current reasoning effort");
  await page.click("#chipModel");
  await waitFor(page, () => document.getElementById("sheetWrap").classList.contains("on"), "model sheet back to medium");
  await page.evaluate(() => {
    const row = [...document.querySelectorAll("#sheetBody .srow")].find(r => r.querySelector(".n")?.textContent.trim() === "medium");
    if (row) row.click();
  });
  await waitForMain(`window.__rope.state.sessions.get(window.__rope.state.selected)?.state?.reasoning_effort === "medium"`,
    "reasoning effort switched back to medium", 10000);
  ok("reasoning effort is at the top of the model sheet and updates the session state");
  await shot(page, "22-model.png");

  console.log("28. delete a conversation from the sidebar");
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar for delete");
  const totalBefore = await mainEval("window.__rope.state.catalogTotal");
  const delTarget = await mainEval(`(() => {
    const s = window.__rope.state;
    const row = s.catalog.find(x => x.name !== s.selected && x.activity === "idle");
    return row ? row.name : null;
  })()`);
  if (!delTarget) fail("no idle, unselected session available to delete");
  else {
    await page.evaluate(name => document.querySelector(`.side-item[data-session="${name}"] .side-del`)?.click(), delTarget);
    const confirming = await waitFor(page, n =>
      document.querySelector(`.side-item[data-session="${n}"]`)?.classList.contains("confirming"), "delete confirmation row", 5000, delTarget);
    if (!confirming) {
      const dbg = await page.evaluate(name => ({
        confirmDelete: null,
        rows: [...document.querySelectorAll(".side-item")].map(r => r.dataset.session + " :: " + r.className),
        html: document.getElementById("sideList").innerHTML.slice(0, 600),
      }), delTarget);
      dbg.confirmDelete = await mainEval("window.__rope.state.confirmDelete");
      console.log("  [delete-debug]", JSON.stringify(dbg));
      fail("confirmation row did not appear for " + delTarget);
    }
    await page.evaluate(name => document.querySelector(`.side-item[data-session="${name}"] [data-del="1"]`)?.click(), delTarget);
    const gone = await waitForMain(`!window.__rope.state.catalog.some(x => x.name === __a)`,
      "deleted session gone from the catalog", 10000, delTarget);
    const totalAfter = await mainEval("window.__rope.state.catalogTotal");
    if (!gone) fail("session still in catalog after delete");
    if (totalAfter !== totalBefore - 1) fail(`catalog total ${totalBefore} -> ${totalAfter}, want ${totalBefore - 1}`);
    ok(`deleted ${delTarget} with inline confirmation (total ${totalBefore} -> ${totalAfter})`);
  }
  await shot(page, "23-delete.png");

  console.log("29. catalog pagination and server-side filter");
  for (let i = 0; i < 25; i++) {
    await mainEval(`window.__rope.request({ type: "create_session", name: "pag-" + __a + "-x" })`, i);
  }
  await waitForMain(`window.__rope.state.catalogTotal >= 30 && window.__rope.state.catalog.length <= 20`,
    "catalog reports a total beyond the loaded window", 15000);
  const pageState = await mainEval(`({ rows: window.__rope.state.catalog.length, total: window.__rope.state.catalogTotal })`);
  if (pageState.rows > 20) fail(`first page holds ${pageState.rows} rows, want <= 20`);
  const moreVisible = await page.evaluate(() => !document.getElementById("sideMore").hidden);
  if (!moreVisible) fail("Load more is not visible while more rows exist");
  await page.click("#sideMore");
  const widened = await waitForMain(`window.__rope.state.catalog.length === Math.min(window.__rope.state.catalogTotal, 40) && window.__rope.state.catalog.length > ${pageState.rows}`,
    "Load more widened the window to two pages", 15000);
  if (!widened) fail("Load more did not widen the loaded window");
  const rows2 = await mainEval("window.__rope.state.catalog.length");
  // The filter runs server-side over ALL sessions: pag-0-x was created first,
  // so it sits beyond the first page — a client-only filter would miss it.
  await page.evaluate(() => {
    const f = document.getElementById("sideFilter");
    f.value = "pag-0-x";
    f.dispatchEvent(new Event("input"));
  });
  await waitForMain(`window.__rope.state.catalogTotal === 1 && window.__rope.state.catalog.length === 1 && window.__rope.state.catalog[0].name === "pag-0-x"`,
    "server-side filter matched a session beyond the loaded window", 15000);
  await shot(page, "24-filter.png");
  await page.evaluate(() => {
    const f = document.getElementById("sideFilter");
    f.value = "";
    f.dispatchEvent(new Event("input"));
  });
  await waitForMain(`window.__rope.state.catalogTotal >= 30`, "filter reset restored the full catalog", 15000);
  ok(`pagination: ${pageState.rows}/${pageState.total} loaded, Load more -> ${rows2} rows, filter matched a page-2 row server-side`);

  console.log("30. agents: selection, delegated child chat, and parent navigation");
  await page.click("#newChat");
  await waitFor(page, idleProbe, "new agent chat ready");
  await page.click("#chipAgent");
  await waitFor(page, () => document.getElementById("agentList")?.children.length >= 2, "agent picker rows");
  await page.evaluate(() => [...document.querySelectorAll("#agentList .srow")]
    .find(row => row.querySelector(".n")?.textContent === "Review")?.click());
  await waitForMain(`window.__rope.state.sessions.get(window.__rope.state.selected)?.state?.agent === "review"`, "review agent selected");
  await page.fill("#input", "/agent assistant");
  await page.keyboard.press("Enter");
  await waitForMain(`window.__rope.state.sessions.get(window.__rope.state.selected)?.state?.agent == null`, "assistant restored by /agent");
  await sendPrompt(page, "rope-e2e-agent");
  await waitFor(page, () => !!document.querySelector(".subagent-card button"), "subagent card opens chat");
  if (!(await page.locator(".subagent-card small").textContent()).includes("rope-e2e-agent-child")) fail("subagent task preview is missing");
  const rootAgentSession = await mainEval("window.__rope.state.selected");
  await page.click(".subagent-card button");
  await waitForMain(`window.__rope.state.sessions.get(window.__rope.state.selected)?.parent?.session === __a`, "child chat with parent link", 10000, rootAgentSession);
  await waitFor(page, () => document.getElementById("chatInner")?.textContent?.includes("Child review is complete."), "child answer visible");
  await page.reload({ waitUntil: "domcontentloaded" });
  await waitForMain(`window.__rope.state.sessions.get(window.__rope.state.selected)?.parent?.session === __a`, "child chat restored after reload", 10000, rootAgentSession);
  await page.click("#tbParent");
  await waitForMain(`window.__rope.state.selected === __a`, "returned to parent chat", 10000, rootAgentSession);
  await shot(page, "25-agent.png");
  ok("agent picker, /agent, child chat, reload, and parent navigation work");

  console.log("31. scroll stick: the reading position survives a live turn; the jump arrow returns");
  await page.click("#tbMenu");
  await waitFor(page, () => document.getElementById("app").classList.contains("side-open"), "sidebar open for new chat");
  await page.click("#newChat");
  await waitFor(page, () => document.getElementById("app").classList.contains("on") && !document.querySelector("#chatInner .msg"), "empty new chat rendered");
  await waitFor(page, idleProbe, "stick check chat ready");
  await sendPrompt(page, "Stick check one");
  await page.fill("#input", "Stick check two");
  await page.keyboard.press("Enter");
  // Wait until the reply makes the chat scrollable by more than the jump
  // arrow's own threshold, so "scrolled back" is observable.
  await waitFor(page, () => {
    const c = document.getElementById("chat");
    return c.scrollHeight - c.clientHeight > 150;
  }, "stick check chat scrollable", 20000);
  // Scroll away mid-generation: the stream must not drag the reader back. The
  // scripted reply handed to this turn is long once the scripted conversation
  // is spent and short before that, so the tolerances follow the scrollable
  // range. A scroll that arrives while the renderer has just pinned the bottom
  // is deliberately ignored (it was not the reader's own), so a reader who
  // keeps scrolling gets through: the check re-scrolls until the app agrees.
  const range = await page.evaluate(() => {
    const c = document.getElementById("chat");
    const away = c.scrollHeight - c.clientHeight;
    c.scrollTop = 0;
    c.dispatchEvent(new Event("scroll"));
    return away;
  });
  const hold = Math.max(30, Math.round(range * 0.3));
  for (let attempt = 0; attempt < 3; attempt++) {
    await page.waitForTimeout(300);
    const away = await page.evaluate(() => {
      const c = document.getElementById("chat");
      const gap = c.scrollHeight - c.scrollTop - c.clientHeight;
      if (gap < 40) { c.scrollTop = 0; c.dispatchEvent(new Event("scroll")); }
      return gap;
    });
    if (away > hold) break;
  }
  const mid = await page.evaluate(() => ({
    generating: document.getElementById("tbPhase").classList.contains("generating"),
    jumpOn: document.getElementById("jump").classList.contains("on"),
    gap: document.getElementById("chat").scrollHeight - document.getElementById("chat").scrollTop - document.getElementById("chat").clientHeight,
  }));
  if (!mid.generating) fail("stick check turn finished before the mid-generation check ran");
  if (!mid.jumpOn) fail("floating jump arrow is not shown after scrolling back");
  if (mid.gap < hold) fail(`the live stream dragged the reader back mid-turn (gap=${mid.gap}, wanted at least ${hold} of ${range})`);
  await waitFor(page, idleProbe, "stick check turn settled", 45000);
  const held = await page.evaluate(() => document.getElementById("chat").scrollHeight - document.getElementById("chat").scrollTop - document.getElementById("chat").clientHeight);
  if (held < hold) fail(`the completed turn pulled the view back to the bottom (gap=${held}, wanted at least ${hold} of ${range})`);
  await page.click("#jump");
  await page.waitForTimeout(400);
  const back = await page.evaluate(() => ({
    gap: document.getElementById("chat").scrollHeight - document.getElementById("chat").scrollTop - document.getElementById("chat").clientHeight,
    jumpOn: document.getElementById("jump").classList.contains("on"),
  }));
  if (back.gap > 8) fail(`jump arrow did not return to the bottom (gap=${back.gap})`);
  if (back.jumpOn) fail("jump arrow stays shown at the bottom");
  // Back at the bottom, a fresh render follows the bottom again.
  await sendPrompt(page, "Stick check three");
  await page.waitForTimeout(500); // let a few deltas stream in
  const follows = await page.evaluate(() => document.getElementById("chat").scrollHeight - document.getElementById("chat").scrollTop - document.getElementById("chat").clientHeight);
  if (follows > 25) fail(`the view stopped following the bottom after the jump (gap=${follows})`);
  await waitFor(page, idleProbe, "follow-the-bottom turn settled", 45000);
  ok("scrolled-back view survives a live turn; the floating arrow returns and following resumes");

  console.log("32. text size control (Aa sheet + /font, persisted)");
  await page.click("#tbFont");
  await waitFor(page, () => document.getElementById("sheetTitle").textContent === "Text size & alerts", "viewer sheet");
  if (await page.evaluate(() => document.querySelectorAll("#fontRows .srow").length) !== 5) fail("text size sheet does not list five sizes");
  await page.evaluate(() => [...document.querySelectorAll("#sheetBody .srow")].find(r => r.textContent.includes("Extra large"))?.click());
  await waitForMain(`getComputedStyle(document.documentElement).getPropertyValue("--fs").trim() === "1.4"`, "--fs set by the sheet");
  const zoom = await page.evaluate(() => getComputedStyle(document.getElementById("chatInner")).zoom);
  if (!String(zoom).includes("1.4")) fail(`chat zoom is ${JSON.stringify(zoom)}, expected 1.4`);
  if (await mainEval("window.__rope.prefs.fontScale") !== 1.4) fail("font scale not kept in prefs");
  await page.fill("#input", "/font small");
  await page.keyboard.press("Enter");
  await waitForMain(`window.__rope.prefs.fontScale === 0.9`, "/font small applied");
  await page.reload({ waitUntil: "domcontentloaded" });
  await waitFor(page, () => document.getElementById("app").classList.contains("on"), "app after reload");
  await waitForMain(`getComputedStyle(document.documentElement).getPropertyValue("--fs").trim() === "0.9"`, "font scale restored after reload");
  await page.fill("#input", "/font normal");
  await page.keyboard.press("Enter");
  await waitForMain(`window.__rope.prefs.fontScale === 1`, "text size reset to normal");
  await shot(page, "26-font.png");
  ok("Aa sheet and /font scale the conversation live and persist across reload");

  console.log("33. context gauge paints and tracks its track");
  const gauge = await page.evaluate(() => {
    const fill = document.getElementById("ctxFill");
    const track = document.getElementById("ctxBar");
    const live = { fill: fill.getBoundingClientRect(), track: track.getBoundingClientRect() };
    // Deterministic ends of the range, without the width transition in the way.
    fill.style.transition = "none";
    fill.style.width = "100%";
    const full = fill.getBoundingClientRect();
    fill.style.width = "0%";
    const empty = fill.getBoundingClientRect();
    fill.style.transition = "";
    return {
      liveFill: { w: live.fill.width, h: live.fill.height },
      track: { w: live.track.width, h: live.track.height },
      full: full.width,
      empty: empty.width,
      text: document.getElementById("ctxText").textContent,
    };
  });
  if (gauge.track.h < 4) fail(`context gauge track is ${gauge.track.h.toFixed(1)}px tall`);
  if (gauge.liveFill.h < 4) fail(`context gauge fill is ${gauge.liveFill.h.toFixed(1)}px tall (an inline box ignores height)`);
  if (gauge.liveFill.w <= 0) fail(`context gauge shows no fill although the strip reads "${gauge.text}"`);
  if (Math.abs(gauge.full - gauge.track.w) > 1) fail(`100% fill is ${gauge.full.toFixed(1)}px inside a ${gauge.track.w.toFixed(1)}px track`);
  if (gauge.empty > 1) fail(`0% fill is still ${gauge.empty.toFixed(1)}px wide`);
  // Review screenshot with the fill mid-range, so the strip is legible.
  await page.evaluate(() => {
    const fill = document.getElementById("ctxFill");
    fill.style.transition = "none";
    fill.style.width = "55%";
  });
  await shot(page, "27-gauge.png");
  await mainEval(`(() => {
    const fill = document.getElementById("ctxFill");
    fill.style.transition = "";
    fill.style.width = "";
    window.__rope.renderAll();
  })()`);
  ok("context gauge paints a box, follows the conversation, and never overflows its track");

  console.log("34. turn-end alerts: notification, tab mark, alerts sheet");
  // A turn-end alert needs a permission (granted for this context) and a page
  // that is not in the foreground. Every headless tab reports itself visible,
  // so the away signal is installed in the page's own JS world — the one the
  // page script runs in, reached through CDP.
  const alertCtx = await browser.newContext({
    viewport: { width: 390, height: 844 },
    deviceScaleFactor: 2,
    isMobile: true,
    hasTouch: true,
    permissions: ["notifications"],
  });
  const apage = await alertCtx.newPage();
  const acdp = await alertCtx.newCDPSession(apage);
  apage.on("pageerror", e => pageErrors.push("alerts: " + String(e)));
  await apage.goto(server.url, { waitUntil: "domcontentloaded" });
  if (await apage.evaluate(() => document.getElementById("auth").style.display !== "none")) {
    await apage.fill("#authToken", "e2e-token");
    await apage.click("#authGo");
  }
  await waitFor(apage, () => document.getElementById("app").classList.contains("on"), "alerts page connected", 20000);
  await apage.click("#tbMenu");
  await waitFor(apage, () => document.getElementById("app").classList.contains("side-open"), "alerts sidebar open");
  await apage.click("#newChat");
  await waitFor(apage, () => document.body.dataset.snapshot === "1", "alerts page attached to a conversation", 20000);
  const setAway = on => mainEvalOn(acdp, `(() => {
    if (!window.__awayInstalled) {
      window.__awayInstalled = true;
      const focused = document.hasFocus.bind(document);
      Object.defineProperty(document, "hidden", { configurable: true, get: () => window.__hidden === true });
      document.hasFocus = () => window.__focused !== false && focused();
    }
    window.__hidden = ${on};
    window.__focused = ${!on};
    document.dispatchEvent(new Event("visibilitychange"));
    return { hidden: document.hidden, focus: document.hasFocus() };
  })()`);
  // In the foreground the page shows its own phase line and chime, so it must
  // not raise a system alert.
  await sendPrompt(apage, "Turn while the page is in the foreground");
  if (await mainEvalOn(acdp, "window.__rope.alerts().length") !== 0) fail("a foreground page raised a turn-end alert");
  if (await setAway(true) && (await mainEvalOn(acdp, "document.hidden")) !== true) fail("away signal not applied");
  await sendPrompt(apage, "Turn while the page is hidden");
  let raised = [];
  for (let i = 0; i < 40; i++) {
    raised = await mainEvalOn(acdp, "window.__rope.alerts()");
    if (raised.length && raised[0].channel !== "tab") break;
    await new Promise(r => setTimeout(r, 250));
  }
  const marks = await apage.evaluate(() => ({
    title: document.title,
    badge: document.querySelector("link[rel='icon']").href.includes("circle"),
  }));
  if (raised.length !== 1) fail(`hidden turn raised ${raised.length} alerts, expected 1`);
  if (raised[0]?.kind !== "done") fail(`alert kind is "${raised[0]?.kind}", expected "done"`);
  if (raised[0]?.channel === "tab") fail("a browser that allows notifications fell back to the tab mark");
  const delivered = await mainEvalOn(acdp, `(async () => {
    const worker = await navigator.serviceWorker.ready;
    return (await worker.getNotifications()).map(n => ({ title: n.title, body: n.body, session: n.data?.session }));
  })()`);
  if (!delivered.some(n => n.session === raised[0]?.session && n.body === raised[0]?.body)) {
    fail("the browser did not receive the turn-end notification");
  }
  if (!raised[0]?.body) fail("the alert carries no preview of the finished turn");
  if (!raised[0]?.title) fail("the alert does not name the conversation");
  if (marks.title !== "(1) Rope") fail(`tab title is "${marks.title}" while a conversation waits`);
  if (!marks.badge) fail("favicon badge missing while a conversation waits");
  await shot(apage, "28-alerts-tab.png");
  // Coming back to the page clears the mark.
  await setAway(false);
  await waitFor(apage, () => document.title === "Rope", "tab mark clears when the page comes back", 10000);
  // The sheet states what this browser can actually do, and its switch works.
  await apage.click("#tbFont");
  await waitFor(apage, () => document.getElementById("sheetTitle").textContent === "Text size & alerts", "alerts rows in the viewer sheet");
  if (await apage.evaluate(() => document.querySelectorAll("#alertRows .srow").length) !== 2) fail("viewer sheet does not offer a sound and a notification row");
  if (!/notifications here: allowed/.test(await apage.evaluate(() => document.getElementById("alertRows").textContent))) {
    fail("viewer sheet does not report this browser's notification state");
  }
  await shot(apage, "29-alerts-sheet.png");
  await apage.evaluate(() => [...document.querySelectorAll("#alertRows .srow")]
    .find(r => r.textContent.includes("Turn-end notification")).click());
  await waitFor(apage, () => [...document.querySelectorAll("#alertRows .srow")]
    .some(r => r.textContent.includes("Turn-end notification") && r.textContent.trim().endsWith("off")), "notification row switched off");
  await apage.evaluate(() => {
    document.getElementById("sheetX").click();
    document.title = "Rope";
  });
  await setAway(true);
  await sendPrompt(apage, "Turn with alerts switched off");
  await new Promise(r => setTimeout(r, 1500));
  if (await mainEvalOn(acdp, "window.__rope.alerts().length") !== 1) fail("notifications off still raised another alert");
  if (await apage.evaluate(() => document.title) !== "Rope") fail("notifications off still marked the tab");
  await alertCtx.close();
  ok("finished turns alert a backgrounded page with a notification and a tab mark, and can be turned off");

  console.log("35. soft keyboard: the frame follows the visible viewport, both bars stay on screen");
  // Mobile browsers shrink the *visual* viewport for a keyboard and then pan a
  // too-tall page to reveal the field — which is how the top bars disappear.
  // Chrome keeps window.innerHeight through that; Firefox shrinks it as well,
  // so driving visualViewport covers both. The viewport object is a per-world
  // binding, so the fake keyboard has to be installed in the page's own world.
  const kb = await mainEval(`(() => {
    const vv = window.visualViewport;
    const seen = { innerHeight: window.innerHeight, vvHeight: vv.height };
    const visible = 420;
    Object.defineProperty(vv, "height", { configurable: true, get: () => visible });
    document.getElementById("input").focus();
    document.getElementById("searchbar").classList.add("on");
    vv.dispatchEvent(new Event("resize"));
    const box = id => document.getElementById(id).getBoundingClientRect();
    return {
      seen,
      visible,
      frame: box("app").height,
      topTop: box("topbar").top,
      topBottom: box("topbar").bottom,
      searchTop: box("searchbar").top,
      searchBottom: box("searchbar").bottom,
      composerBottom: box("composer").bottom,
      chatHeight: box("chat").height,
      kbd: document.body.classList.contains("kbd"),
      stripShown: getComputedStyle(document.getElementById("strip")).display !== "none",
      docScroll: document.documentElement.scrollHeight - window.innerHeight,
      bodyScroll: document.body.scrollHeight - window.innerHeight,
    };
  })()`);
  if (Math.abs(kb.frame - kb.visible) > 1) fail(`frame is ${kb.frame.toFixed(0)}px tall with ${kb.visible}px visible`);
  if (kb.topTop < -0.5) fail(`top bar is ${(-kb.topTop).toFixed(0)}px above the screen with the keyboard up`);
  if (kb.topBottom > kb.visible) fail(`top bar bottom at ${kb.topBottom.toFixed(0)} is below the ${kb.visible}px visible viewport`);
  if (kb.searchTop < kb.topBottom - 1 || kb.searchBottom > kb.visible) fail(`search row at ${kb.searchTop.toFixed(0)}…${kb.searchBottom.toFixed(0)} is not on screen under the top bar`);
  if (Math.abs(kb.composerBottom - kb.visible) > 1) fail(`composer bottom is at ${kb.composerBottom.toFixed(0)}, expected the ${kb.visible}px visible edge`);
  if (kb.chatHeight <= 0) fail("chat area collapsed entirely with the keyboard up");
  if (!kb.kbd) fail("keyboard-up state not detected");
  if (kb.stripShown) fail("status strip still takes a composer line while the keyboard is up");
  if (kb.docScroll > 0 || kb.bodyScroll > 0) fail(`the page itself scrolls by ${Math.max(kb.docScroll, kb.bodyScroll)}px, so a pan can move the bars away`);
  await shot(page, "30-keyboard.png");
  ok("keyboard-height viewport keeps the top bar, the search row, and the composer on screen");

  if (pageErrors.length) {
    fail("page errors: " + pageErrors.slice(0, 3).join(" | "));
  }
} catch (e) {
  fail("driver error: " + e.message);
  try { await shot(page, "99-crash.png"); } catch {}
} finally {
  await browser.close();
  server.child.kill("SIGTERM");
  await new Promise(r => { server.child.once("exit", r); setTimeout(r, 3000).unref?.(); });
}

console.log(`\n${failures.length === 0 ? "PASS" : "FAIL"} — ${failures.length} failure(s), ${screenshots.length} screenshots in ${shotsDir}`);
process.exit(failures.length ? 1 : 0);
