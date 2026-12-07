import { esc, toast } from "./helpers.js";
import { LS, S, prefs, savePrefs, events } from "./state.js";
import { select } from "./protocol.js";

// Tell the user that a turn ended while this page is not in the foreground.
// Every layer here exists because browsers gate the Notification API hard: it
// is missing on iPhone/iPad Safari tabs, unavailable on a plain http origin,
// and refused until the user allows it. So an alert always leaves a cheap,
// universal mark as well — the tab title and its icon carry the number of
// conversations waiting — and the note in the Alerts sheet says exactly what
// to change when the system notification is the part that is missing.

const APP = "Rope";
const NOTIF_ICON = "/icon-512.png";
const HINT_KEY = "rope.notifyHint";
let waiting = 0; // conversations whose turn ended while the page was away
let workerReady = null;

/* ---------- chime and buzz ---------- */

// A page may only start an AudioContext inside a user gesture, so the chime
// for the first finished turn would be swallowed on phones. Warm it up once
// at the first tap.
let audio = null;
function warmAudio() {
  const Ctor = window.AudioContext || window.webkitAudioContext;
  if (!Ctor) return;
  try {
    audio = new Ctor();
    if (audio.state === "suspended") audio.resume().catch(() => {});
  } catch {}
}
document.addEventListener("pointerdown", warmAudio, { once: true });
document.addEventListener("keydown", warmAudio, { once: true });

function chime() {
  if (!prefs.sound) return;
  try {
    audio = audio || new (window.AudioContext || window.webkitAudioContext)();
    if (audio.state === "suspended") audio.resume();
    const t = audio.currentTime;
    for (const [f, at, dur] of [[880, 0, 0.09], [1318, 0.11, 0.16]]) {
      const o = audio.createOscillator(), g = audio.createGain();
      o.frequency.value = f; o.type = "sine";
      g.gain.setValueAtTime(0.001, t + at);
      g.gain.exponentialRampToValueAtTime(0.12, t + at + 0.015);
      g.gain.exponentialRampToValueAtTime(0.001, t + at + dur);
      o.connect(g).connect(audio.destination);
      o.start(t + at); o.stop(t + at + dur + 0.05);
    }
  } catch {}
}

// Where the browser can buzz (Android), a short pattern marks the end of a
// turn even when notifications are refused. It belongs to the turn-end alert,
// not to the completion sound, so prefs.notify gates it.
function buzz(kind) {
  try { navigator.vibrate?.(kind === "done" ? [40, 60, 40] : [90, 50, 90]); } catch {}
}

/* ---------- capability ---------- */

function installed() {
  return navigator.standalone === true
    || (window.matchMedia && matchMedia("(display-mode: standalone)").matches)
    || (window.matchMedia && matchMedia("(display-mode: fullscreen)").matches);
}
function appleTab() {
  return /Apple/.test(navigator.vendor || "") && (navigator.maxTouchPoints || 0) > 1 && !installed();
}
// "granted" | "default" | "denied" | "needs-https" | "needs-install" | "unsupported"
function capability() {
  if (!window.isSecureContext) return "needs-https";
  if (typeof Notification === "undefined") return appleTab() ? "needs-install" : "unsupported";
  return Notification.permission;
}
const NOTES = {
  granted: "Allowed by the browser.",
  default: "The browser has not been asked yet — tap this row and it asks once. Notifications appear only while this page is in the background.",
  denied: "The browser has blocked notifications for this site. Allow them in its site permissions, then turn this on again.",
  "needs-https": `Notifications are unavailable on ${location.host}: browsers only allow them over https, or over http to localhost. Reach Rope through an https address (a reverse proxy, or Tailscale Serve) or through a forwarded http://localhost, and this switch works.`,
  "needs-install": "Safari on iPhone and iPad only notifies from a web app added to the Home Screen: Share ▸ Add to Home Screen, open Rope from its icon, then turn this on.",
  unsupported: "This browser has no notification support. The tab title and its icon still mark finished conversations.",
};

function askPermission() {
  return new Promise(resolve => {
    if (typeof Notification === "undefined") return resolve("unsupported");
    try {
      // Older Safari takes a callback instead of returning a promise; resolving
      // twice is harmless, so support both shapes.
      const pending = Notification.requestPermission(resolve);
      if (pending && typeof pending.then === "function") pending.then(resolve);
    } catch { resolve("denied") }
  });
}

/* ---------- the mark a background tab always leaves ---------- */

function iconMarkup(dot) {
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">`
    + `<rect width="24" height="24" rx="6" fill="#0f1115"/>`
    + `<path d="M7 12h10M8 8h8M9.5 16h5" stroke="#4f8cff" stroke-width="2" stroke-linecap="round"/>`
    + (dot ? `<circle cx="18" cy="18" r="5.2" fill="#f0564a" stroke="#0f1115" stroke-width="1.6"/>` : "")
    + `</svg>`;
}
function paintTab() {
  document.title = waiting ? `(${waiting}) ${APP}` : APP;
  const link = document.querySelector("link[rel='icon']");
  if (link) link.href = "data:image/svg+xml," + encodeURIComponent(iconMarkup(waiting > 0));
  // An installed web app gets a real badged icon where the browser has one.
  if (waiting && navigator.setAppBadge) navigator.setAppBadge(waiting).catch(() => {});
  if (!waiting && navigator.clearAppBadge) navigator.clearAppBadge().catch(() => {});
}
function markWaiting() {
  waiting++;
  paintTab();
}
function settled() {
  if (!waiting || document.hidden || !document.hasFocus()) return;
  waiting = 0;
  paintTab();
}
document.addEventListener("visibilitychange", settled);
window.addEventListener("focus", settled);

/* ---------- the system notification ---------- */

// A service worker keeps the click handler alive when the page is backgrounded
// and is what Android browsers prefer; without one (plain http, or a browser
// that hides it) the page posts the notification itself.
function attachWorker() {
  if (workerReady || !navigator.serviceWorker?.register) return;
  try {
    navigator.serviceWorker.addEventListener("message", e => {
      if (e.data?.type === "open") openSession(e.data.session);
    });
    workerReady = navigator.serviceWorker.register("/sw.js")
      .then(() => navigator.serviceWorker.ready)
      .catch(err => { console.warn("notification worker unavailable", err); return null; });
  } catch (err) { console.warn("notification worker unavailable", err); }
}
attachWorker();

function openSession(session) {
  window.focus();
  if (session && session !== S.selected) select(session);
}

async function notify(title, body, session) {
  const options = {
    body,
    tag: `rope:${session || ""}`,
    renotify: true,
    silent: !prefs.sound,
    icon: NOTIF_ICON,
    badge: NOTIF_ICON,
    data: { session },
  };
  const worker = await workerReady;
  if (worker) {
    try {
      await worker.showNotification(title, options);
      return { channel: "worker" };
    } catch (err) { console.warn("worker notification failed", err); }
  }
  try {
    const note = new Notification(title, options);
    note.onclick = () => { note.close(); openSession(session); };
    return { channel: "page" };
  } catch (err) {
    console.warn("page notification failed", err);
    return { channel: "tab", error: err.message };
  }
}

/* ---------- the alert itself ---------- */

const AWAY = () => document.hidden || !document.hasFocus();
// A preview, not a transcript: markdown markup is noise inside a notification.
const clip = text => (text || "")
  .replace(/```[\s\S]*?```/g, " (code) ")
  .replace(/[#>*_`~|]/g, "")
  .replace(/\s+/g, " ")
  .trim()
  .slice(0, 110);

// kind: "done" | "error" | "approval"
// newest last; channel records the browser's accepted delivery path
const raised = [];
function alertTurn({ session, title, kind, text }) {
  if (!prefs.notify || !AWAY()) return; // a foreground page shows its own phase line
  const label = clip(title) || APP;
  if (!document.hidden) buzz(kind);
  markWaiting();
  const body = kind === "approval" ? `needs approval${text ? `: ${clip(text)}` : ""}`
    : kind === "error" ? `stopped: ${clip(text) || "the turn failed"}`
    : clip(text) || "turn finished";
  const entry = { session, kind, title: label, body, channel: "tab" };
  if (capability() === "granted") {
    notify(label, body, session).then(result => Object.assign(entry, result));
  } else if (!LS.get(HINT_KEY, false)) {
    LS.set(HINT_KEY, true);
    toast(`${label}: ${kind === "approval" ? "needs approval" : "finished"} — /notify adds a system notification`);
  }
  raised.push(entry);
  if (raised.length > 25) raised.shift();
}
const alertHistory = () => raised;

// process every protocol transition, even when rendering is paused or coalesced
events.addEventListener("session", ({ detail: { snap, previous } }) => {
  const st = snap.state;
  if (snap.session_id !== S.selected || !previous || previous.phase === st.phase) return;
  const ended = st.phase === "idle" && !st.compacting;
  if (ended || st.phase === "error") chime();
  if (!ended && st.phase !== "error" && st.phase !== "approval") return;
  const kind = st.phase === "error" ? "error" : st.phase === "approval" ? "approval" : "done";
  alertTurn({
    session: snap.session_id,
    title: st.title || snap.session_id,
    kind,
    text: kind === "error" ? (st.error || st.notice)
      : kind === "approval" ? st.approval?.call?.name
      : snap.blocks.findLast(b => b.kind === "assistant" && b.content)?.content,
  });
});

const seenActivity = new Map();
events.addEventListener("catalog", () => {
  const rows = new Set();
  for (const s of S.catalog) {
    rows.add(s.name);
    const before = seenActivity.get(s.name);
    seenActivity.set(s.name, s.activity);
    if (before === undefined || before === s.activity || s.name === S.selected) continue;
    if (s.activity === "approval") alertTurn({ session: s.name, title: s.title || s.name, kind: "approval" });
    else if (s.activity === "idle") alertTurn({ session: s.name, title: s.title || s.name, kind: "done" });
  }
  for (const name of seenActivity.keys()) if (!rows.has(name)) seenActivity.delete(name);
});

/* ---------- the Alerts rows of the viewer sheet ---------- */

function describe() {
  const state = capability();
  return { state, note: NOTES[state] || NOTES.unsupported };
}

// Turning the alert on is the moment to ask: browsers only grant the
// permission inside a user gesture.
async function setNotify(on) {
  prefs.notify = on;
  if (on) {
    const cap = capability();
    if (cap === "default") {
      attachWorker();
      const answer = await askPermission();
      if (answer !== "granted") toast(`The browser did not allow notifications (${answer})`, "err");
    } else if (cap !== "granted") {
      // The switch is on, but this browser cannot grant anything: say why
      // rather than leaving the user waiting for a prompt that never comes.
      toast(NOTES[cap] || NOTES.unsupported, "err");
    }
  }
  if (!on) { waiting = 0; paintTab(); }
  savePrefs();
  return capability();
}

// Rows for the viewer sheet; `refresh` repaints them after a toggle.
function alertRows(body, refresh) {
  const row = (name, badge, on, note, onclick) => {
    const el = document.createElement("div");
    el.className = "srow";
    el.innerHTML = `<div class="t"><div class="n">${name}</div><div class="s">${esc(note)}</div></div>`
      + `<span class="badge${on ? " vision" : ""}">${badge}</span>`;
    el.onclick = onclick;
    body.appendChild(el);
    return el;
  };
  row("Completion sound", prefs.sound ? "on" : "off", prefs.sound, "Chime when a turn ends or stops.",
    () => { prefs.sound = !prefs.sound; savePrefs(); refresh(); });
  const state = describe();
  // A wanted alert and a granted permission are two different things: the row
  // says "allow" until the browser has actually said yes, so the first tap
  // asks for permission instead of switching the alert off.
  const granted = state.state === "granted";
  const askable = state.state === "default";
  const live = prefs.notify && (granted || askable);
  const badge = !prefs.notify ? "off" : granted ? "on" : askable ? "allow" : "n/a";
  row("Turn-end notification", badge, live, state.note,
    async () => { await setNotify(!(prefs.notify && granted)); refresh(); });
  const WORD = {
    granted: "allowed",
    default: "not decided yet — the browser asks when you turn it on",
    denied: "blocked by the browser",
    "needs-https": "needs an https address",
    "needs-install": "needs the home-screen install",
    unsupported: "not supported in this browser",
  };
  const status = document.createElement("div");
  status.className = "sheet-note";
  status.textContent = `System notifications here: ${WORD[state.state] || state.state}.`
    + (installed() ? " Running as an installed app." : "");
  body.appendChild(status);
}

export { alertTurn, chime, buzz, capability, describe, alertRows, setNotify, alertHistory };
