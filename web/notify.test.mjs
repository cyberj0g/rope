import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, test } from "node:test";
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";

let server, browser, context, page, origin;
before(async () => {
  server = createServer(async (req, res) => {
    const file = req.url === "/" ? "index.html" : req.url.replace(/^\/(?:assets\/)?/, "");
    if (!/^(?:index\.html|styles\.css|sw\.js|manifest\.webmanifest|[\w-]+\.png|js\/(?:vendor\/)?[\w.-]+\.(?:js|mjs))$/.test(file)) {
      res.writeHead(404).end(); return;
    }
    try {
      res.setHeader("Content-Type", file.endsWith(".html") ? "text/html"
        : file.endsWith(".css") ? "text/css" : file.endsWith(".png") ? "image/png"
        : file.endsWith(".webmanifest") ? "application/manifest+json" : "text/javascript");
      res.end(await readFile(new URL(file, import.meta.url)));
    } catch { res.writeHead(404).end(); }
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  origin = `http://127.0.0.1:${server.address().port}`;
});
after(async () => {
  if (server) await new Promise(resolve => server.close(resolve));
});
beforeEach(async () => {
  browser = await chromium.launch({
    executablePath: process.env.ROPE_E2E_BROWSER || undefined,
    args: ["--no-sandbox", "--disable-dev-shm-usage"],
  });
  context = await browser.newContext({ permissions: ["notifications"] });
  page = await context.newPage();
  await page.addInitScript(() => {
    localStorage.setItem("rope.token", JSON.stringify("test-token"));
    localStorage.setItem("rope.prefs", JSON.stringify({ sound: false }));
    // feed protocol messages without a live model or server
    window.WebSocket = class {
      static OPEN = 1;
      readyState = 1;
      send() {}
      close() {}
    };
    window.deliver = message => window.__rope.state.socket.onmessage({ data: JSON.stringify(message) });
    window.away = () => {
      Object.defineProperty(document, "hidden", { configurable: true, value: true });
      document.hasFocus = () => false;
    };
  });
});
afterEach(async () => {
  await page.evaluate(async () => {
    const worker = await navigator.serviceWorker.getRegistration();
    if (worker) for (const note of await worker.getNotifications()) note.close();
  });
  await browser.close();
});

async function waitForNotification() {
  for (let i = 0; i < 60; i++) {
    const notes = await page.evaluate(async () => (await (await navigator.serviceWorker.ready).getNotifications())
      .map(note => ({ title: note.title, body: note.body, data: note.data })));
    if (notes.length) return notes;
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  const state = await page.evaluate(() => ({ alerts: window.__rope.alerts(), permission: Notification.permission }));
  assert.fail(`the browser did not receive a service worker notification: ${JSON.stringify(state)}`);
}

for (const suspended of [false, true]) test(`a fast background turn delivers once${suspended ? " with a suspended frame" : ""}`, async () => {
  await page.goto(origin);
  await page.evaluate(async suspended => {
    await navigator.serviceWorker.ready;
    const session = suspended ? "suspended" : "fast";
    window.__rope.state.selected = session;
    deliver({ type: "snapshot", snapshot: {
      session_id: session, seq: 0, blocks: [], state: { phase: "idle", title: session },
    } });
  }, suspended);
  await page.waitForFunction(() => document.body.dataset.phase === "idle");
  await page.evaluate(suspended => {
    // queue a visible frame, then hide the tab before the frame can run
    if (suspended) {
      window.requestAnimationFrame = () => 1;
      window.__rope.renderAll();
    }
    away();
    for (const [seq, phase] of [[1, "generating"], [2, "idle"], [2, "idle"]]) {
      deliver({ type: "event", update: {
        session_id: window.__rope.state.selected, seq,
        changes: [{ type: "state", state: { phase, title: window.__rope.state.selected } }],
      } });
    }
  }, suspended);
  assert.equal((await waitForNotification()).length, 1);
  assert.equal(await page.evaluate(() => window.__rope.alerts().length), 1);
  assert.equal(await page.title(), "(1) Rope");
});

test("a reconnect snapshot reports a missed completion without replaying it", async () => {
  await page.goto(origin);
  await page.evaluate(() => {
    away();
    window.__rope.state.selected = "reconnect";
    deliver({ type: "snapshot", snapshot: {
      session_id: "reconnect", seq: 5, blocks: [], state: { phase: "generating", title: "Reconnect" },
    } });
  });
  assert.equal(await page.evaluate(() => window.__rope.alerts().length), 0);
  await page.evaluate(() => {
    for (let i = 0; i < 2; i++) deliver({ type: "snapshot", snapshot: {
      session_id: "reconnect", seq: 9, blocks: [], state: { phase: "idle", title: "Reconnect" },
    } });
  });
  assert.equal((await waitForNotification())[0].title, "Reconnect");
  assert.equal(await page.evaluate(() => window.__rope.alerts().length), 1);
});

test("the first alert waits for service worker activation", async () => {
  await page.addInitScript(() => {
    let release;
    const held = new Promise(resolve => { release = resolve; });
    const register = navigator.serviceWorker.register.bind(navigator.serviceWorker);
    navigator.serviceWorker.register = async (...args) => { await held; return register(...args); };
    window.releaseWorker = release;
  });
  await page.goto(origin);
  await page.evaluate(async () => {
    away();
    const { alertTurn } = await import("/assets/js/notify.js");
    alertTurn({ session: "first", title: "First turn", kind: "done", text: "Ready" });
    releaseWorker();
  });
  assert.equal((await waitForNotification())[0].title, "First turn");
  assert.equal(await page.evaluate(() => window.__rope.alerts()[0].channel), "worker");
});

test("failed notification delivery is recorded as a tab fallback", async () => {
  await page.goto(origin);
  await page.evaluate(async () => {
    await navigator.serviceWorker.ready;
    ServiceWorkerRegistration.prototype.showNotification = async () => { throw new Error("worker failed"); };
    window.Notification = class {
      static permission = "granted";
      constructor() { throw new Error("page notifications unavailable"); }
    };
    away();
    const { alertTurn } = await import("/assets/js/notify.js");
    alertTurn({ session: "failed", kind: "done" });
  });
  await page.waitForFunction(() => window.__rope.alerts()[0]?.error, null, { timeout: 3000 });
  assert.equal(await page.evaluate(() => window.__rope.alerts()[0].channel), "tab");
  assert.equal(await page.title(), "(1) Rope");
});
