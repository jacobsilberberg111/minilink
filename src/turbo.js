// MiniLink Turbo viewer: shows the Mac helper's hardware H.264 stream (decoded with WebCodecs) and
// sends mouse and keyboard input back. The wire format is described in mac/turbo/main.swift; the
// app's bridge delivers each message as one WebSocket message.

import { touch } from './ui.js';
import { installTouch, keyFor, plainText } from './turbotouch.js';

const T = { hello: 0x01, frame: 0x03, status: 0x05, stats: 0x06, cursor: 0x07, input: 0x10, keyframe: 0x11, settings: 0x12, ack: 0x13 };

/** WebSocket close code the bridge uses when the helper on the Mac can't be reached. */
export const CLOSE_UNREACHABLE = 4001;

// bitrate is the most a stream may use: the Mac adapts below it to what the link carries.
// maxWidth 'fit' captures at the window's own pixel width (sharp, and far fewer pixels than the
// Mac's 4K); 0 is the Mac's native resolution.
export const QUALITIES = [
  { id: 'low', label: 'Data saver', fps: 30, bitrate: 5_000_000, maxWidth: 1280 },
  { id: 'balanced', label: 'Balanced', fps: 60, bitrate: 24_000_000, maxWidth: 'fit' },
  { id: 'high', label: 'Sharpest', fps: 60, bitrate: 45_000_000, maxWidth: 0 },
];

/**
 * Turbo Ultra: the Mac's display switches to a mode the size of this screen, Retina when Windows
 * scales its own (so everything looks the same size as on Windows), and the stream is captured at
 * exactly this screen's pixels, at 120 fps when the screen refreshes that fast. The cursor is drawn
 * here from the Mac's cursor shapes, so it moves with no delay and there's only one.
 * @param {{ width: number, height: number, scale: number, hz: number }} screen physical pixels
 */
export function ultraQuality({ width, height, scale, hz }) {
  const retina = scale >= 1.25;
  const fast = hz >= 100 && width * height <= 2560 * 1600;
  return {
    id: 'ultra', label: 'Ultra', fps: fast ? 120 : 60, bitrate: 60_000_000, maxWidth: width, localCursor: true,
    display: {
      width: retina ? Math.round(width / scale) : width,
      height: retina ? Math.round(height / scale) : height,
      hz: fast ? 120 : 60,
      retina,
    },
  };
}

/** Frames the decoder may queue before acks are held back (which makes the Mac send fewer). */
const MAX_DECODE_QUEUE = 2;

// Smoothing: decoded frames are shown on the screen's refresh at the pace the Mac captured them,
// delayed by just enough to hide how unevenly the network delivers them (Wi-Fi bunches frames up).
// The delay follows the 97th percentile of recent lateness, within these limits.
const MAX_SMOOTHING_MS = 90;
const LATENESS_WINDOW_MS = 3000;

// A dot shows where the mouse is right away; the Mac's own arrow follows in the picture.
const DOT_CURSOR = `url("data:image/svg+xml,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><circle cx="5" cy="5" r="3" fill="white" stroke="black" stroke-width="1.5"/></svg>',
)}") 5 5, crosshair`;

/** Splits Annex B H.264 into NAL units (without start codes). */
function* nalUnits(buf) {
  let start = -1;
  for (let i = 0; i + 3 <= buf.length;) {
    if (buf[i] === 0 && buf[i + 1] === 0 && (buf[i + 2] === 1 || (buf[i + 2] === 0 && buf[i + 3] === 1))) {
      if (start >= 0) yield buf.subarray(start, i);
      i += buf[i + 2] === 1 ? 3 : 4;
      start = i;
    } else {
      i++;
    }
  }
  if (start >= 0) yield buf.subarray(start);
}

/** The WebCodecs codec string (avc1.PPCCLL) from a keyframe's SPS, or null if it has none. */
export function codecFromKeyframe(data) {
  for (const nal of nalUnits(data)) {
    if ((nal[0] & 0x1f) === 7 && nal.length >= 4) {
      return `avc1.${[nal[1], nal[2], nal[3]].map((b) => b.toString(16).padStart(2, '0')).join('')}`;
    }
  }
  return null;
}

export class TurboViewer extends EventTarget {
  /**
   * @param {HTMLElement} host where the picture goes
   * @param {{ ctrlAsCmd: () => boolean, scale: boolean, quality: object, log: (line: string) => void }} opts
   */
  constructor(host, opts) {
    super();
    this.host = host;
    this.opts = opts;
    this.ws = null;
    this.decoder = null;
    this.codec = null;
    this.waitingForKey = true;
    this.heldAcks = 0;
    this.lastMove = 0;
    this.moveTimer = null;
    this.pendingMove = null;
    this.cleanup = [];
    this.counters = { frames: 0, drawn: 0, bytes: 0, keyframes: 0, decodeMs: 0, late: 0 };
    // Decode start times by chunk timestamp, for the decode-time stat.
    this.sent = new Map();
    this.gotPicture = false;
    this.macStats = null;

    // Smoothing (see the top): decoded frames wait here for their moment on screen.
    this.queue = [];
    this.transits = []; // [when, ms from the Mac's capture clock to here], for the quickest lately
    this.lateness = []; // [when, ms later than the quickest]
    this.smoothing = 0;
    this.raf = 0;
    this.requestedWidth = null;

    this.canvas = document.createElement('canvas');
    this.canvas.className = 'turbo-canvas';
    this.canvas.tabIndex = 0;
    this.canvas.style.cursor = DOT_CURSOR;
    // Drawn on the screen's refresh through the compositor: no tearing.
    this.ctx = this.canvas.getContext('2d', { alpha: false });
    this.setScale(opts.scale);
    host.append(this.canvas);
    this.installInput();
    // On a touch screen the picture works like a trackpad and can be zoomed.
    this.touchCtl = touch ? installTouch(this, (e) => this.send(T.input, e), this.on.bind(this)) : null;

    // Balanced follows the window's size: a big change asks the Mac for a picture that fits.
    this.resizeObs = new ResizeObserver(() => {
      clearTimeout(this.refitTimer);
      this.refitTimer = setTimeout(() => this.refit(), 800);
    });
    this.resizeObs.observe(host);
    const tick = () => {
      this.present();
      this.raf = requestAnimationFrame(tick);
    };
    this.raf = requestAnimationFrame(tick);
  }

  connect(url) {
    const ws = new WebSocket(url);
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    ws.onopen = () => {
      this.opts.log('turbo: connected to the bridge; asking for the stream');
      this.applyQuality(this.opts.quality);
    };
    ws.onmessage = (e) => this.onMessage(new Uint8Array(e.data));
    ws.onclose = (e) => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.emit('close', { code: e.code, reason: e.reason });
    };
    this.statsTimer = setInterval(() => this.reportStats(), 1000);
  }

  disconnect() {
    const ws = this.ws;
    this.ws = null;
    try { ws?.close(); } catch { /* already closed */ }
    clearInterval(this.statsTimer);
    clearTimeout(this.moveTimer);
    clearTimeout(this.refitTimer);
    cancelAnimationFrame(this.raf);
    this.resizeObs?.disconnect();
    this.dropQueue();
    try { this.decoder?.close(); } catch { /* already closed */ }
    this.decoder = null;
    for (const off of this.cleanup) off();
    this.cleanup = [];
    this.touchCtl?.disconnect();
    this.canvas.remove();
  }

  focus() {
    this.canvas.focus({ preventScroll: true });
  }

  setScale(fit) {
    // Touch screens always fit the picture, and zoom with a pinch.
    this.canvas.classList.toggle('native', !fit && !touch);
    const changed = this.opts.scale !== fit;
    this.opts.scale = fit;
    if (changed && this.ws) this.refit(true);
  }

  /** The capture width to ask for: the window's pixel width for 'fit', else the quality's own. */
  captureWidth(q) {
    if (q.maxWidth !== 'fit') return q.maxWidth;
    // Shown at the Mac's own pixels (not fitted), or zoomable on touch: the full resolution.
    if (!this.opts.scale || touch) return 0;
    const w = this.host.getBoundingClientRect().width * (window.devicePixelRatio || 1);
    return Math.max(960, Math.ceil(w / 16) * 16);
  }

  applyQuality(q) {
    this.opts.quality = q;
    this.requestedWidth = this.captureWidth(q);
    const settings = { fps: q.fps, bitrate: q.bitrate, maxWidth: this.requestedWidth };
    if (q.display) settings.display = q.display;
    if (q.localCursor) settings.localCursor = true;
    this.showCursor();
    // Developer check of the whole path without screen permission: localStorage
    // 'minilink.turboTest' = 'pattern' or 'noise' streams the helper's test picture instead.
    let test = null;
    try { test = localStorage.getItem('minilink.turboTest'); } catch { /* storage unavailable */ }
    if (test) {
      settings.test = test;
      window.__minilinkTurbo = this;
    }
    this.send(T.settings, settings);
  }

  /** After a resize: restart the stream at the new size if it changed enough to matter. */
  refit(force = false) {
    const q = this.opts.quality;
    if (!q || !this.ws) return;
    const w = this.captureWidth(q);
    const was = this.requestedWidth ?? w;
    if (force || (w === 0) !== (was === 0) || Math.abs(w - was) / Math.max(was, 1) > 0.12) {
      this.opts.log(`turbo: window changed; asking for ${w || 'native'} wide`);
      this.applyQuality(q);
    }
  }

  /** Sends one key by its KeyboardEvent.code. The Windows key is ⌘; with "Ctrl = ⌘", so is Ctrl. */
  sendKey(code, down, repeat = false) {
    if (this.opts.ctrlAsCmd()) {
      if (code === 'ControlLeft') code = 'MetaLeft';
      else if (code === 'ControlRight') code = 'MetaRight';
    }
    this.send(T.input, { t: 'key', code, down, repeat });
  }

  /**
   * The mouse pointer over the picture: a dot (the Mac's own arrow follows in the video), or with
   * localCursor the Mac's cursor shape itself, at the Mac's size (2x picture, hot spot in points).
   */
  showCursor() {
    if (!this.opts.quality?.localCursor) {
      this.canvas.style.cursor = DOT_CURSOR;
      return;
    }
    const c = this.macCursor;
    if (!c) {
      this.canvas.style.cursor = 'default';
      return;
    }
    const url = `data:image/png;base64,${c.png}`;
    const x = Math.round(c.x);
    const y = Math.round(c.y);
    this.canvas.style.cursor = `image-set(url("${url}") 2x) ${x} ${y}, default`;
    // Without image-set the picture shows at twice the size; better than no cursor.
    if (!this.canvas.style.cursor.includes('image-set')) this.canvas.style.cursor = `url("${url}") ${x * 2} ${y * 2}, default`;
  }

  /** Lets go of every key and button held on the Mac. */
  release() {
    this.send(T.input, { t: 'release' });
  }

  /** Presses keys in order and releases them in reverse, e.g. ['MetaLeft', 'Space']. */
  sendCombo(codes) {
    for (const code of codes) this.send(T.input, { t: 'key', code, down: true });
    for (const code of [...codes].reverse()) this.send(T.input, { t: 'key', code, down: false });
    this.focus();
  }

  /** Presses one key while holding modifier keys (codes like 'MetaLeft'). */
  pressKey(code, mods = []) {
    this.sendCombo([...mods, code]);
  }

  /**
   * Types text as key presses on a US keyboard (for a phone's on-screen keyboard), with any
   * held modifiers. Returns the characters a US keyboard can't type.
   */
  typeText(text, mods = []) {
    const skipped = [];
    for (const ch of plainText(text)) {
      const k = keyFor(ch);
      if (!k) {
        skipped.push(ch);
        continue;
      }
      this.sendCombo([...mods, ...(k.shift ? ['ShiftLeft'] : []), k.code]);
    }
    return skipped;
  }

  emit(name, detail) {
    this.dispatchEvent(new CustomEvent(name, { detail }));
  }

  send(type, payload) {
    if (this.ws?.readyState !== WebSocket.OPEN) return;
    const body = payload === undefined ? new Uint8Array(0) : new TextEncoder().encode(JSON.stringify(payload));
    const msg = new Uint8Array(5 + body.length);
    msg[0] = type;
    new DataView(msg.buffer).setUint32(1, body.length);
    msg.set(body, 5);
    this.ws.send(msg);
  }

  onMessage(data) {
    const type = data[0];
    const payload = data.subarray(5);
    if (type === T.frame) {
      this.onFrame(payload, data.length);
    } else if (type === T.stats) {
      try { this.macStats = JSON.parse(new TextDecoder().decode(payload)); } catch { /* ignore */ }
    } else if (type === T.cursor) {
      try { this.macCursor = JSON.parse(new TextDecoder().decode(payload)); } catch { return; }
      this.showCursor();
    } else if (type === T.hello || type === T.status) {
      let info = {};
      try { info = JSON.parse(new TextDecoder().decode(payload)); } catch { /* ignore */ }
      this.emit(type === T.hello ? 'hello' : 'status', info);
    }
  }

  onFrame(payload, size) {
    this.counters.bytes += size;
    this.counters.frames++;
    const key = (payload[0] & 1) === 1;
    const video = payload.subarray(9);
    // Acknowledge right away unless the decoder is falling behind; held acks go out as it drains.
    if (this.decoder && this.decoder.decodeQueueSize > MAX_DECODE_QUEUE) this.heldAcks++;
    else this.send(T.ack);

    if (key) {
      this.counters.keyframes++;
      const codec = codecFromKeyframe(video);
      if (codec && (codec !== this.codec || !this.decoder || this.decoder.state === 'closed')) this.configure(codec);
      this.waitingForKey = false;
    }
    if (this.waitingForKey || !this.decoder || this.decoder.state !== 'configured') return;
    // The Mac's capture time (µs on its clock) rides through the decoder, so each picture can be
    // shown at the pace it was captured. Re-encodes of a still picture get their own, later time.
    let timestamp = Number(new DataView(payload.buffer, payload.byteOffset + 1, 8).getBigUint64(0));
    if (this.lastChunkTs !== undefined && timestamp <= this.lastChunkTs) timestamp = this.lastChunkTs + 1;
    this.lastChunkTs = timestamp;
    this.sent.set(timestamp, performance.now());
    try {
      this.decoder.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp, data: video }));
    } catch (e) {
      this.decoderFailed(e);
    }
  }

  configure(codec) {
    try { this.decoder?.close(); } catch { /* already closed */ }
    this.codec = codec;
    this.decoder = new VideoDecoder({
      output: (frame) => this.draw(frame),
      error: (e) => this.decoderFailed(e),
    });
    this.decoder.addEventListener('dequeue', () => {
      while (this.heldAcks > 0 && this.decoder?.decodeQueueSize <= MAX_DECODE_QUEUE) {
        this.heldAcks--;
        this.send(T.ack);
      }
    });
    this.decoder.configure({ codec, optimizeForLatency: true });
    this.opts.log(`turbo: decoding ${codec}`);
  }

  decoderFailed(e) {
    this.opts.log(`turbo: decoder error (${e?.message || e}); asking for a fresh keyframe`);
    this.dropQueue();
    try { this.decoder?.close(); } catch { /* already closed */ }
    this.decoder = null;
    this.codec = null;
    this.waitingForKey = true;
    while (this.heldAcks > 0) {
      this.heldAcks--;
      this.send(T.ack);
    }
    this.send(T.keyframe);
  }

  /** A decoded picture: work out when it should be on screen, and queue it for the refresh. */
  draw(frame) {
    const now = performance.now();
    const started = this.sent.get(frame.timestamp);
    if (started !== undefined) {
      this.sent.delete(frame.timestamp);
      this.counters.decodeMs += now - started;
    }
    // How long from capture (on the Mac's clock) to here. The quickest lately is the network's
    // best case; anything above it is jitter, which the smoothing delay absorbs.
    const captured = frame.timestamp / 1000;
    const transit = now - captured;
    this.transits.push([now, transit]);
    while (this.transits.length && now - this.transits[0][0] > LATENESS_WINDOW_MS * 2) this.transits.shift();
    const quickest = Math.min(...this.transits.map((t) => t[1]));
    this.lateness.push([now, transit - quickest]);
    while (this.lateness.length && now - this.lateness[0][0] > LATENESS_WINDOW_MS) this.lateness.shift();
    const sorted = this.lateness.map((l) => l[1]).sort((a, b) => a - b);
    const p97 = sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * 0.97))] || 0;
    const target = Math.min(MAX_SMOOTHING_MS, p97 + 2);
    // Rise quickly when the network gets worse, settle slowly when it recovers.
    this.smoothing = target > this.smoothing ? this.smoothing * 0.6 + target * 0.4 : this.smoothing * 0.985 + target * 0.015;
    this.queue.push({ frame, due: captured + quickest + this.smoothing });
    // Never hold more than a few pictures: if they pile up, show the newest straight away.
    if (this.queue.length > 6) this.present(true);
  }

  /** Each screen refresh: show the newest picture whose moment has come. */
  present(catchUp = false) {
    if (!this.queue.length) return;
    const now = performance.now();
    let pick = -1;
    for (let i = 0; i < this.queue.length; i++) {
      if (catchUp || this.queue[i].due <= now + 4) pick = i;
    }
    if (pick < 0) return;
    for (let i = 0; i < pick; i++) {
      this.queue[i].frame.close();
      this.counters.late++;
    }
    const { frame } = this.queue[pick];
    this.queue.splice(0, pick + 1);
    if (this.canvas.width !== frame.displayWidth || this.canvas.height !== frame.displayHeight) {
      this.canvas.width = frame.displayWidth;
      this.canvas.height = frame.displayHeight;
      this.opts.log(`turbo: picture is ${frame.displayWidth}x${frame.displayHeight}`);
      this.emit('resize');
    }
    this.ctx.drawImage(frame, 0, 0);
    frame.close();
    this.counters.drawn++;
    // The last few seconds of when pictures went up, for checking the pacing.
    this.presented = this.presented || [];
    this.presented.push(now);
    if (this.presented.length > 600) this.presented.shift();
    if (!this.gotPicture) {
      this.gotPicture = true;
      this.emit('picture');
    }
  }

  dropQueue() {
    for (const q of this.queue) {
      try { q.frame.close(); } catch { /* already closed */ }
    }
    this.queue = [];
  }

  reportStats() {
    const c = this.counters;
    this.emit('stats', {
      fps: c.drawn,
      mbps: (c.bytes * 8) / 1e6,
      decodeMs: c.drawn ? c.decodeMs / c.drawn : 0,
      keyframes: c.keyframes,
      width: this.canvas.width,
      height: this.canvas.height,
      smoothingMs: Math.round(this.smoothing),
      skipped: c.late,
      // From the Mac: what the adaptive bitrate is set to, out of the most allowed, and the round trip.
      bitrateMbps: this.macStats ? this.macStats.bitrate / 1e6 : null,
      maxMbps: this.macStats ? this.macStats.targetBitrate / 1e6 : null,
      rttMs: this.macStats?.rttMs ?? null,
    });
    this.counters = { frames: 0, drawn: 0, bytes: 0, keyframes: 0, decodeMs: 0, late: 0 };
    // Frames the decoder dropped never come back out; don't let their start times pile up.
    if (this.sent.size > 120) this.sent.clear();
  }

  // ---------- input ----------

  /** Mouse position as 0…1 of the picture (which may be letterboxed inside the canvas element). */
  pos(e) {
    const rect = this.canvas.getBoundingClientRect();
    const vw = this.canvas.width || 1;
    const vh = this.canvas.height || 1;
    const scale = Math.min(rect.width / vw, rect.height / vh);
    const w = vw * scale;
    const h = vh * scale;
    const left = rect.left + (rect.width - w) / 2;
    const top = rect.top + (rect.height - h) / 2;
    return { x: (e.clientX - left) / w, y: (e.clientY - top) / h };
  }

  on(target, name, fn, opts) {
    target.addEventListener(name, fn, opts);
    this.cleanup.push(() => target.removeEventListener(name, fn, opts));
  }

  installInput() {
    const c = this.canvas;
    let dragging = 0;

    const move = (e) => {
      this.pendingMove = this.pos(e);
      const now = performance.now();
      if (now - this.lastMove >= 6) {
        this.flushMove();
      } else if (!this.moveTimer) {
        this.moveTimer = setTimeout(() => this.flushMove(), 6);
      }
    };
    this.on(c, 'mousemove', (e) => { if (!dragging) move(e); });
    // While a button is held, keep following the mouse outside the picture (drag-select, resizing).
    this.on(window, 'mousemove', (e) => { if (dragging) move(e); });
    this.on(c, 'mousedown', (e) => {
      e.preventDefault();
      this.focus();
      this.flushMove();
      dragging |= 1 << e.button;
      this.send(T.input, { t: 'down', b: e.button, clicks: Math.max(1, e.detail), ...this.pos(e) });
    });
    this.on(window, 'mouseup', (e) => {
      if (!(dragging & (1 << e.button))) return;
      dragging &= ~(1 << e.button);
      this.flushMove();
      this.send(T.input, { t: 'up', b: e.button, clicks: Math.max(1, e.detail), ...this.pos(e) });
    });
    this.on(c, 'contextmenu', (e) => e.preventDefault());
    this.on(c, 'wheel', (e) => {
      e.preventDefault();
      const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? c.clientHeight : 1;
      this.send(T.input, { t: 'scroll', dx: e.deltaX * unit, dy: e.deltaY * unit });
    }, { passive: false });

    const key = (down) => (e) => {
      if (e.key === 'F11') return; // MiniLink's own full-screen toggle
      e.preventDefault();
      e.stopPropagation();
      if (e.code) this.sendKey(e.code, down, e.repeat);
    };
    this.on(c, 'keydown', key(true));
    this.on(c, 'keyup', key(false));
    // Switching away (Alt+Tab, clicking elsewhere) mustn't leave a key or button held on the Mac.
    this.on(c, 'blur', () => this.send(T.input, { t: 'release' }));
  }

  flushMove() {
    clearTimeout(this.moveTimer);
    this.moveTimer = null;
    if (!this.pendingMove) return;
    this.lastMove = performance.now();
    this.send(T.input, { t: 'move', ...this.pendingMove });
    this.pendingMove = null;
  }
}
