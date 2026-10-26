// MiniLink Turbo viewer: shows the Mac helper's hardware H.264 stream (decoded with WebCodecs) and
// sends mouse and keyboard input back. The wire format is described in mac/turbo/main.swift; the
// app's bridge delivers each message as one WebSocket message.

import { touch } from './ui.js';
import { installTouch, keyFor, plainText } from './turbotouch.js';

const T = { hello: 0x01, frame: 0x03, status: 0x05, input: 0x10, keyframe: 0x11, settings: 0x12, ack: 0x13 };

/** WebSocket close code the bridge uses when the helper on the Mac can't be reached. */
export const CLOSE_UNREACHABLE = 4001;

export const QUALITIES = [
  { id: 'low', label: 'Data saver', fps: 30, bitrate: 4_000_000, maxWidth: 1280 },
  { id: 'balanced', label: 'Balanced', fps: 60, bitrate: 12_000_000, maxWidth: 0 },
  { id: 'high', label: 'Sharpest', fps: 60, bitrate: 30_000_000, maxWidth: 0 },
];

/** Frames the decoder may queue before acks are held back (which makes the Mac send fewer). */
const MAX_DECODE_QUEUE = 2;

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
    this.counters = { frames: 0, drawn: 0, bytes: 0, keyframes: 0, decodeMs: 0 };
    // Decode start times by chunk timestamp, for the decode-time stat.
    this.sent = new Map();
    this.gotPicture = false;

    this.canvas = document.createElement('canvas');
    this.canvas.className = 'turbo-canvas';
    this.canvas.tabIndex = 0;
    this.canvas.style.cursor = DOT_CURSOR;
    this.ctx = this.canvas.getContext('2d', { alpha: false, desynchronized: true });
    this.setScale(opts.scale);
    host.append(this.canvas);
    this.installInput();
    // On a touch screen the picture works like a trackpad and can be zoomed.
    this.touchCtl = touch ? installTouch(this, (e) => this.send(T.input, e), this.on.bind(this)) : null;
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
  }

  applyQuality(q) {
    this.opts.quality = q;
    this.send(T.settings, { fps: q.fps, bitrate: q.bitrate, maxWidth: q.maxWidth });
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
    const timestamp = Math.round(performance.now() * 1000);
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

  draw(frame) {
    const started = this.sent.get(frame.timestamp);
    if (started !== undefined) {
      this.sent.delete(frame.timestamp);
      this.counters.decodeMs += performance.now() - started;
    }
    if (this.canvas.width !== frame.displayWidth || this.canvas.height !== frame.displayHeight) {
      this.canvas.width = frame.displayWidth;
      this.canvas.height = frame.displayHeight;
      this.opts.log(`turbo: picture is ${frame.displayWidth}x${frame.displayHeight}`);
      this.emit('resize');
    }
    this.ctx.drawImage(frame, 0, 0);
    frame.close();
    this.counters.drawn++;
    if (!this.gotPicture) {
      this.gotPicture = true;
      this.emit('picture');
    }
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
    });
    this.counters = { frames: 0, drawn: 0, bytes: 0, keyframes: 0, decodeMs: 0 };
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
      let code = e.code;
      if (this.opts.ctrlAsCmd()) {
        if (code === 'ControlLeft') code = 'MetaLeft';
        else if (code === 'ControlRight') code = 'MetaRight';
      }
      if (code) this.send(T.input, { t: 'key', code, down, repeat: e.repeat });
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
