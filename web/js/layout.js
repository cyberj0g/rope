// Keep the whole frame inside the part of the screen the user can actually
// see. A soft keyboard shrinks the *visual* viewport while the layout
// viewport — and with it `100dvh` and every fixed overlay — keeps its old
// size, so a full-height layout buries the composer behind the keyboard and
// the browser pans the page to reveal the focused field, sliding the top bar
// off screen. Exporting the visible height as `--app-h` lets the frame, the
// sidebar, and the sheets sit above the keyboard with nothing left to pan.
const viewport = window.visualViewport;
// Tallest visible height seen while no field had focus: the room we get back
// when the keyboard is away. Comparing against it is the only reliable way to
// spot a keyboard, because browsers report the shrink differently (Chrome
// keeps window.innerHeight, Firefox shrinks it with the visual viewport).
let bare = 0;

function editing() {
  const el = document.activeElement;
  if (!el) return false;
  return el.isContentEditable || /^(input|textarea|select)$/i.test(el.tagName);
}

function sync() {
  const height = Math.round(viewport ? viewport.height : window.innerHeight);
  if (height < 120) return; // never trust a degenerate measurement
  document.documentElement.style.setProperty("--app-h", `${height}px`);
  if (!editing()) bare = Math.max(bare, height);
  // More than a browser-chrome-sized drop while a field is focused is a keyboard.
  document.body.classList.toggle("kbd", editing() && bare > 0 && height < bare - 140);
}

if (viewport) {
  viewport.addEventListener("resize", sync);
  viewport.addEventListener("scroll", sync);
}
window.addEventListener("resize", sync);
window.addEventListener("orientationchange", sync);
document.addEventListener("focusin", sync);
document.addEventListener("focusout", sync);
sync();

export { sync };
