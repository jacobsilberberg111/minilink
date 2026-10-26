// Touch control for the Turbo viewer on a phone or tablet. The screen works like a laptop trackpad:
// one finger moves the Mac's pointer, a tap clicks, a double-tap-and-hold drags, two fingers scroll,
// a two-finger tap or a long press right-clicks, and a pinch zooms the picture (which then follows
// the pointer). Also turns typed text into key presses, for the phone's on-screen keyboard.

/** How far the pointer moves for a finger movement, before acceleration. */
const SPEED = 1.4;
const TAP_MS = 250;
const TAP_SLOP = 10;
const DOUBLE_TAP_MS = 320;
const LONG_PRESS_MS = 550;
/** Keep the pointer at least this far (px) from the edge of the view when zoomed in. */
const FOLLOW_MARGIN = 48;

// US keyboard: characters that need Shift, and those that don't, by KeyboardEvent.code.
const SHIFTED = {
  '~': 'Backquote', '!': 'Digit1', '@': 'Digit2', '#': 'Digit3', '$': 'Digit4', '%': 'Digit5', '^': 'Digit6',
  '&': 'Digit7', '*': 'Digit8', '(': 'Digit9', ')': 'Digit0', '_': 'Minus', '+': 'Equal', '{': 'BracketLeft',
  '}': 'BracketRight', '|': 'Backslash', ':': 'Semicolon', '"': 'Quote', '<': 'Comma', '>': 'Period', '?': 'Slash',
};
const PLAIN = {
  '`': 'Backquote', '-': 'Minus', '=': 'Equal', '[': 'BracketLeft', ']': 'BracketRight', '\\': 'Backslash',
  ';': 'Semicolon', "'": 'Quote', ',': 'Comma', '.': 'Period', '/': 'Slash', ' ': 'Space', '\n': 'Enter', '\t': 'Tab',
};
// The phone's "smart" punctuation, back to what a keyboard types.
const SMART = { '‘': "'", '’': "'", '“': '"', '”': '"', '—': '-', '–': '-', '…': '...', ' ': ' ' };

/** The key (and whether Shift is needed) that types a character, or null if a US keyboard can't. */
export function keyFor(ch) {
  if (/^[a-z]$/.test(ch)) return { code: `Key${ch.toUpperCase()}`, shift: false };
  if (/^[A-Z]$/.test(ch)) return { code: `Key${ch}`, shift: true };
  if (/^[0-9]$/.test(ch)) return { code: `Digit${ch}`, shift: false };
  if (PLAIN[ch]) return { code: PLAIN[ch], shift: false };
  if (SHIFTED[ch]) return { code: SHIFTED[ch], shift: true };
  return null;
}

/** Expands smart punctuation; returns the text as plain keyboard characters. */
export function plainText(text) {
  return [...text].map((c) => SMART[c] ?? c).join('');
}

/**
 * Lays the picture out inside the viewer for zooming and following, and handles touch gestures.
 * `viewer` is a TurboViewer; `sendInput(event)` sends one input event to the Mac.
 */
export function installTouch(viewer, sendInput, on) {
  const { host, canvas } = viewer;
  canvas.classList.add('touch');
  const view = { zoom: 1, left: 0, top: 0 };
  const cursor = { x: 0.5, y: 0.5 };
  let fingers = new Map();
  let gesture = null;
  let lastTap = { at: 0, x: 0, y: 0, clicks: 0 };

  /** Size of the picture on screen at zoom 1 (fitted to the view). */
  const fitted = () => {
    const vw = canvas.width || 16;
    const vh = canvas.height || 9;
    const s = Math.min(host.clientWidth / vw, host.clientHeight / vh);
    return { w: vw * s, h: vh * s };
  };

  /** Applies zoom and position, keeping the picture centred when smaller than the view. */
  const layout = () => {
    const f = fitted();
    const w = f.w * view.zoom;
    const h = f.h * view.zoom;
    const hw = host.clientWidth;
    const hh = host.clientHeight;
    view.left = w <= hw ? (hw - w) / 2 : Math.min(0, Math.max(hw - w, view.left));
    view.top = h <= hh ? (hh - h) / 2 : Math.min(0, Math.max(hh - h, view.top));
    canvas.style.width = `${w}px`;
    canvas.style.height = `${h}px`;
    canvas.style.left = `${view.left}px`;
    canvas.style.top = `${view.top}px`;
  };

  /** When zoomed in, pans so the pointer stays in view. */
  const follow = () => {
    if (view.zoom <= 1) return;
    const f = fitted();
    const w = f.w * view.zoom;
    const h = f.h * view.zoom;
    const px = view.left + cursor.x * w;
    const py = view.top + cursor.y * h;
    if (px < FOLLOW_MARGIN) view.left += FOLLOW_MARGIN - px;
    if (px > host.clientWidth - FOLLOW_MARGIN) view.left -= px - (host.clientWidth - FOLLOW_MARGIN);
    if (py < FOLLOW_MARGIN) view.top += FOLLOW_MARGIN - py;
    if (py > host.clientHeight - FOLLOW_MARGIN) view.top -= py - (host.clientHeight - FOLLOW_MARGIN);
    layout();
  };

  const moveCursor = (dx, dy) => {
    const f = fitted();
    const w = f.w * view.zoom;
    const h = f.h * view.zoom;
    // A faster finger moves the pointer further, like a trackpad.
    const accel = SPEED * (1 + Math.min(2, Math.hypot(dx, dy) / 25));
    cursor.x = Math.min(1, Math.max(0, cursor.x + (dx * accel) / w));
    cursor.y = Math.min(1, Math.max(0, cursor.y + (dy * accel) / h));
    sendInput({ t: 'move', x: cursor.x, y: cursor.y });
    follow();
  };

  const button = (t, b, clicks = 1) => sendInput({ t, b, clicks, x: cursor.x, y: cursor.y });
  const click = (b, clicks = 1) => {
    button('down', b, clicks);
    button('up', b, clicks);
  };

  const mid = (pts) => ({ x: (pts[0].x + pts[1].x) / 2, y: (pts[0].y + pts[1].y) / 2 });
  const spread = (pts) => Math.hypot(pts[0].x - pts[1].x, pts[0].y - pts[1].y);
  const points = () => [...fingers.values()];

  const onStart = (e) => {
    e.preventDefault();
    viewer.focus();
    for (const t of e.changedTouches) fingers.set(t.identifier, { x: t.clientX, y: t.clientY });
    const now = performance.now();
    if (fingers.size === 1) {
      const p = points()[0];
      const again = now - lastTap.at < DOUBLE_TAP_MS && Math.hypot(p.x - lastTap.x, p.y - lastTap.y) < 40;
      gesture = { kind: 'one', at: now, start: p, last: p, moved: 0, dragging: again, clicks: 1, longPressed: false };
      // A second tap right after the first holds the button down, to drag (or double-click).
      if (again) {
        gesture.clicks = lastTap.clicks + 1;
        button('down', 0, gesture.clicks);
      }
      gesture.timer = setTimeout(() => {
        if (gesture?.kind === 'one' && gesture.moved < TAP_SLOP && !gesture.dragging) {
          gesture.longPressed = true;
          click(2);
        }
      }, LONG_PRESS_MS);
    } else if (fingers.size === 2) {
      if (gesture?.kind === 'one') {
        clearTimeout(gesture.timer);
        if (gesture.dragging) button('up', 0);
      }
      const pts = points();
      const m = mid(pts);
      gesture = { kind: 'two', at: now, start: m, mid: m, spread: spread(pts), zoom: view.zoom, mode: null };
    }
  };

  const onMove = (e) => {
    e.preventDefault();
    for (const t of e.changedTouches) {
      if (fingers.has(t.identifier)) fingers.set(t.identifier, { x: t.clientX, y: t.clientY });
    }
    if (!gesture) return;
    if (gesture.kind === 'one' && fingers.size === 1) {
      const p = points()[0];
      const dx = p.x - gesture.last.x;
      const dy = p.y - gesture.last.y;
      gesture.last = p;
      gesture.moved += Math.abs(dx) + Math.abs(dy);
      if (dx || dy) moveCursor(dx, dy);
    } else if (gesture.kind === 'two' && fingers.size === 2) {
      const pts = points();
      const m = mid(pts);
      const d = spread(pts);
      // Decide once the fingers have clearly moved: apart or together is a pinch, together in
      // one direction is a scroll. (The midpoint drifts a little during any pinch.)
      if (!gesture.mode) {
        const apart = Math.abs(d - gesture.spread);
        const along = Math.hypot(m.x - gesture.start.x, m.y - gesture.start.y);
        if (apart > 18 && apart > along) gesture.mode = 'pinch';
        else if (along > 12 && along >= apart) {
          gesture.mode = 'scroll';
          gesture.mid = gesture.start;
        }
      }
      if (gesture.mode === 'pinch') {
        // Zoom about the point between the fingers.
        const rect = host.getBoundingClientRect();
        const fx = m.x - rect.left;
        const fy = m.y - rect.top;
        const before = { x: (fx - view.left) / (fitted().w * view.zoom), y: (fy - view.top) / (fitted().h * view.zoom) };
        view.zoom = Math.min(5, Math.max(1, (gesture.zoom * d) / gesture.spread));
        view.left = fx - before.x * fitted().w * view.zoom;
        view.top = fy - before.y * fitted().h * view.zoom;
        layout();
      } else if (gesture.mode === 'scroll') {
        const dy = m.y - gesture.mid.y;
        const dx = m.x - gesture.mid.x;
        if (Math.abs(dy) + Math.abs(dx) > 2) {
          // Fingers moving up scroll the page down, as on the phone itself.
          sendInput({ t: 'scroll', dx: -dx * 2, dy: -dy * 2 });
          gesture.mid = m;
        }
      }
    }
  };

  const onEnd = (e) => {
    e.preventDefault();
    for (const t of e.changedTouches) fingers.delete(t.identifier);
    if (!gesture || fingers.size > 0) return;
    const g = gesture;
    gesture = null;
    const now = performance.now();
    if (g.kind === 'one') {
      clearTimeout(g.timer);
      const tapped = g.moved < TAP_SLOP && now - g.at < TAP_MS && !g.longPressed;
      if (g.dragging) {
        button('up', 0, g.clicks);
        lastTap = tapped ? { at: now, x: g.start.x, y: g.start.y, clicks: g.clicks } : { at: 0, x: 0, y: 0, clicks: 0 };
      } else if (tapped) {
        click(0);
        lastTap = { at: now, x: g.start.x, y: g.start.y, clicks: 1 };
      }
    } else if (g.kind === 'two' && !g.mode && now - g.at < 300) {
      click(2);
    }
  };

  on(canvas, 'touchstart', onStart, { passive: false });
  on(canvas, 'touchmove', onMove, { passive: false });
  on(canvas, 'touchend', onEnd, { passive: false });
  on(canvas, 'touchcancel', onEnd, { passive: false });
  const ro = new ResizeObserver(layout);
  ro.observe(host);
  on(viewer, 'resize', layout);
  return { layout, disconnect: () => ro.disconnect() };
}
