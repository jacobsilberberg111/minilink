import RFB from '@novnc/novnc';
import { h, icon, toast, onMac, here } from './ui.js';
import { invoke, listen, store, subscribe } from './store.js';
import { readText, writeText, macToPc } from './clipboard.js';
import { enableVirtualDisplay, ensureVirtualDisplay } from './vdisplay.js';
import { slog, logLines, clearLog, onLog } from './screenlog.js';
import { TurboViewer, QUALITIES, CLOSE_UNREACHABLE, ultraQuality } from './turbo.js';
import { phoneKeyboard } from './phonekeys.js';
import { keyFor, plainText } from './turbotouch.js';

// X11 keysyms. macOS Screen Sharing treats Super as the Command key.
const XK = {
  Control_L: 0xffe3, Control_R: 0xffe4, Super_L: 0xffeb, Super_R: 0xffec, Alt_L: 0xffe9, Shift_L: 0xffe1,
  space: 0x20, Tab: 0xff09, Escape: 0xff1b, q: 0x71, w: 0x77, h: 0x68, n: 0x6e, '3': 0x33, '4': 0x34, '5': 0x35, F3: 0xffc0,
};
// The same keys as KeyboardEvent.code values, which is what Turbo takes.
const CODE = {
  Control_L: 'ControlLeft', Super_L: 'MetaLeft', Alt_L: 'AltLeft', Shift_L: 'ShiftLeft', space: 'Space', Tab: 'Tab',
  Escape: 'Escape', q: 'KeyQ', w: 'KeyW', h: 'KeyH', '4': 'Digit4', F3: 'F3',
};

// RFB encoding numbers (from noVNC's core/encodings.js, which the package doesn't export).
const ENC = { raw: 0, copyRect: 1, rre: 2, hextile: 5, zlib: 6, tight: 7, zrle: 16, jpeg: 21, h264: 50, tightPng: -260 };
const PSEUDO = { desktopSize: -223, lastRect: -224, cursor: -239, desktopName: -307, compressLevel0: -256 };
const ENC_NAMES = Object.fromEntries(Object.entries(ENC).map(([k, v]) => [v, k]));
// Pseudo-encodings: messages about the session rather than pixels.
const PSEUDO_NAMES = {
  [-223]: 'DesktopSize', [-224]: 'LastRect', [-239]: 'Cursor', [-258]: 'QEMUExtendedKeyEvent',
  [-261]: 'QEMULedEvent', [-307]: 'DesktopName', [-308]: 'ExtendedDesktopSize', [-309]: 'Xvp',
  [-312]: 'Fence', [-313]: 'ContinuousUpdates', [-316]: 'ExtendedMouseButtons',
  [0x574d5664]: 'VMwareCursor', [-1063131698]: 'ExtendedClipboard',
};
const encName = (e) => ENC_NAMES[e] ?? PSEUDO_NAMES[e]
  ?? (e >= -32 && e <= -23 ? `QualityLevel${e + 32}` : e >= -256 && e <= -247 ? `CompressLevel${e + 256}` : String(e));

// Picture formats, most efficient first. If the Mac's picture arrives black, MiniLink steps down
// this list: "auto" is noVNC's full list (H.264, Tight, JPEG…), "raw" is uncompressed and
// understood by every VNC server.
const FORMATS = [
  { id: 'auto', label: 'Auto (fastest)' },
  { id: 'basic', label: 'Basic', encodings: [ENC.copyRect, ENC.zrle, ENC.hextile, ENC.zlib, ENC.rre, ENC.raw] },
  { id: 'raw', label: 'Raw (most compatible)', encodings: [ENC.copyRect, ENC.raw] },
];

// For now the picture-format fallback is off: always use noVNC's default formats and don't step
// down when the picture is black. Flip this back on to re-enable the Format picker and fallback.
const FORMAT_FALLBACK = false;

const PREFS_KEY = 'minilink.screen';
const prefs = Object.assign({ scale: true, ctrlAsCmd: !onMac, quality: 6, syncClipboard: true, format: 'auto', turbo: false, turboQuality: 'balanced' }, safeLoad());

function safeLoad() {
  try { return JSON.parse(localStorage.getItem(PREFS_KEY) || '{}'); } catch { return {}; }
}
function savePrefs() {
  try { localStorage.setItem(PREFS_KEY, JSON.stringify(prefs)); } catch { /* private mode */ }
}

let r = {};
let rfb = null;
// The Turbo viewer, when the screen is shown through MiniLink Turbo instead of Screen Sharing.
let turbo = null;
let state = 'idle'; // idle | connecting | connected | error
let lastClipSent = null;
let lastClipFromMac = null;
let visible = false;
let wantConnected = false;
let blackCheck = null;
// Format of the current connection, the formats tried since the user pressed Connect,
// and the next format to reconnect with after the current session closes.
let format = prefs.format;
let triedFormats = [];
let nextFormat = null;
let diag = null;
// The Mac login password, kept for typing into the lock screen when the user asks.
let macPassword = '';

const combos = [
  { label: 'Spotlight', keys: ['Super_L', 'space'], hint: '⌘ Space' },
  { label: 'Switch apps', keys: ['Super_L', 'Tab'], hint: '⌘ Tab' },
  { label: 'Quit app', keys: ['Super_L', 'q'], hint: '⌘ Q' },
  { label: 'Close window', keys: ['Super_L', 'w'], hint: '⌘ W' },
  { label: 'Hide app', keys: ['Super_L', 'h'], hint: '⌘ H' },
  { label: 'Force Quit…', keys: ['Super_L', 'Alt_L', 'Escape'], hint: '⌥ ⌘ Esc' },
  { label: 'Mission Control', keys: ['F3'], hint: 'F3' },
  { label: 'Screenshot (area)', keys: ['Super_L', 'Shift_L', '4'], hint: '⇧ ⌘ 4' },
  { label: 'Lock screen', keys: ['Control_L', 'Super_L', 'q'], hint: '⌃ ⌘ Q' },
];

function sendCombo(keys) {
  if (turbo) {
    turbo.sendCombo(keys.map((k) => CODE[k]));
    return;
  }
  if (!rfb) return;
  const syms = keys.map((k) => XK[k]);
  for (const s of syms) rfb.sendKey(s, null, true);
  for (const s of [...syms].reverse()) rfb.sendKey(s, null, false);
  rfb.focus();
}

/** Marks a toolbar control as desktop only (hidden on a phone, where space is short). */
function deskOnly(el) {
  el.classList.add('desk-only');
  return el;
}

function toggle(label, key, onchange) {
  const input = h('input', { type: 'checkbox', checked: prefs[key] });
  input.addEventListener('change', () => {
    prefs[key] = input.checked;
    savePrefs();
    onchange?.(input.checked);
  });
  return h('label.tog', input, h('span.tog-track'), h('span', label));
}

function dropdown(btnContent, items) {
  const wrap = h('div.dropdown',
    h('button.btn.sm', { onclick: (e) => { e.stopPropagation(); wrap.classList.toggle('open'); } }, btnContent, icon('chevron', 12)),
    h('div.menu', items),
  );
  document.addEventListener('click', () => wrap.classList.remove('open'));
  return wrap;
}

function setOverlay(kind, title, body, actions = []) {
  if (!kind) {
    r.overlay.hidden = true;
    return;
  }
  r.overlay.hidden = false;
  r.overlay.replaceChildren(h('div.overlay-inner',
    kind === 'loading' ? h('span.spinner.lg') : h('div.overlay-ico', icon(kind === 'error' ? 'alert' : 'screen', 28)),
    h('h2', title),
    body ? h('p.muted', body) : null,
    actions.length ? h('div.row-gap.center', actions) : null,
  ));
}

function setState(s) {
  state = s;
  r.root.dataset.state = s;
  r.connectBtn.replaceChildren(...(s === 'connected' || s === 'connecting'
    ? [icon('stop', 14), 'Disconnect']
    : [icon('play', 14), 'Connect']));
}

/** Connects to the Mac's screen. `fmt` is only passed when stepping down to a simpler format. */
export async function connect(fmt) {
  if (rfb || turbo || state === 'connecting') return;
  if (prefs.turbo) {
    connectTurbo();
    return;
  }
  const fallback = typeof fmt === 'string';
  format = !FORMAT_FALLBACK ? 'auto' : fallback ? fmt : prefs.format;
  if (!fallback) triedFormats = [];
  triedFormats.push(format);
  wantConnected = true;
  setState('connecting');
  slog(`── ${fallback ? 'reconnecting' : 'connecting'} to the screen (format ${format}, Mac ${store.status?.online ? 'online' : 'offline'}, SSH ${store.status?.ssh_connected ? 'connected' : 'not connected'})`);
  setOverlay('loading', 'Getting the Mac’s virtual display ready…');
  // For now the Screen tab always uses the virtual display.
  await ensureVirtualDisplay(slog);
  setOverlay('loading', fallback ? 'Reconnecting…' : 'Connecting to the screen…');
  let info;
  try {
    info = await invoke('vnc_info');
  } catch (e) {
    slog(`couldn't get screen connection info: ${e}`);
    setState('error');
    setOverlay('error', 'Can’t open the screen', String(e));
    return;
  }
  slog(`Screen Sharing port is ${info.reachable ? 'open' : 'closed'}; signing in as ${info.username}`);
  macPassword = info.password;
  if (!info.reachable) {
    setState('error');
    const s = store.status;
    const canEnable = s?.ssh_connected;
    setOverlay('error',
      s?.online ? 'Screen Sharing is off on the Mac' : 'The Mac is offline',
      s?.online
        ? 'Turn it on in System Settings → General → Sharing → Screen Sharing.'
        : 'Wake it up from the Overview tab, then try again.',
      [
        canEnable ? h('button.btn.primary', { onclick: enableAndConnect }, 'Turn it on for me') : null,
        h('button.btn', { onclick: () => { setState('idle'); connect(); } }, icon('refresh', 14), 'Try again'),
      ].filter(Boolean));
    return;
  }

  // A headless Mac's display sleeps and Screen Sharing then shows black; nudge it awake first.
  wakeDisplay();

  try {
    rfb = new RFB(r.canvasHost, info.url, {
      credentials: { username: info.username, password: info.password },
      wsProtocols: ['binary'],
    });
  } catch (e) {
    rfb = null;
    setState('error');
    setOverlay('error', 'Couldn’t start the viewer', String(e));
    return;
  }
  rfb.scaleViewport = prefs.scale;
  rfb.clipViewport = !prefs.scale;
  rfb.resizeSession = false;
  rfb.qualityLevel = prefs.quality;
  rfb.compressionLevel = 2;
  rfb.focusOnClick = true;
  rfb.showDotCursor = true;
  installKeyRemap(rfb);
  installFormat(rfb, format);
  diag = installLogging(rfb);

  rfb.addEventListener('connect', () => {
    slog(`signed in: RFB ${rfb._rfbVersion}, auth type ${rfb._rfbAuthScheme}${rfb._rfbAuthScheme === 30 ? ' (Apple)' : ''}, screen ${rfb._fbWidth}x${rfb._fbHeight} "${rfb._fbName}"`);
    startSampler();
    setState('connected');
    setOverlay(null);
    rfb.focus();
    syncClipboardToMac();
    checkLock();
    clearTimeout(blackCheck);
    // On a format fallback the display was already woken, so check sooner and skip the extra nudge.
    const stepping = triedFormats.length > 1;
    blackCheck = setTimeout(() => checkForBlack(stepping), stepping ? 3500 : 5000);
  });
  rfb.addEventListener('disconnect', (e) => {
    const clean = e.detail?.clean;
    slog(`disconnected (${clean ? 'clean' : 'unexpected'}); picture updates this session: ${JSON.stringify(diag?.rects || {})}`);
    stopSampler();
    rfb = null;
    clearTimeout(blackCheck);
    r.blackHint.hidden = true;
    r.lockHint.hidden = true;
    if (nextFormat && wantConnected) {
      const f = nextFormat;
      nextFormat = null;
      setState('idle');
      connect(f);
      return;
    }
    if (!wantConnected) {
      setState('idle');
      setOverlay('idle', 'Screen disconnected', null, [h('button.btn.primary', { onclick: connect }, icon('play', 14), 'Connect')]);
      return;
    }
    setState('error');
    setOverlay('error', clean ? 'The Mac closed the screen session' : 'Lost the connection to the screen',
      'This happens when the Mac restarts, sleeps, or someone else takes over the session.',
      [h('button.btn.primary', { onclick: connect }, icon('refresh', 14), 'Reconnect')]);
  });
  rfb.addEventListener('credentialsrequired', (e) => {
    slog(`Mac asked for credentials (${(e.detail?.types || []).join(', ') || 'password'})`);
    rfb.sendCredentials({ username: info.username, password: info.password });
  });
  rfb.addEventListener('securityfailure', (e) => {
    slog(`sign-in refused: ${e.detail?.reason || `status ${e.detail?.status}`}`);
    wantConnected = false;
    setState('error');
    setOverlay('error', 'The Mac refused the login',
      e.detail?.reason || 'Check the username and password in Settings. Your account also needs to be allowed under Screen Sharing → ⓘ on the Mac.',
      [h('button.btn', { onclick: () => (location.hash = '#setup') }, 'Update login')]);
  });
  rfb.addEventListener('clipboard', async (e) => {
    const text = e.detail?.text;
    if (!prefs.syncClipboard || !text || text === lastClipFromMac) return;
    lastClipFromMac = text;
    lastClipSent = text;
    try { await writeText(text); } catch { /* ignore */ }
  });
  rfb.addEventListener('desktopname', (e) => {
    slog(`desktop name: "${e.detail?.name || ''}"`);
    r.title.textContent = e.detail?.name || 'Screen';
  });
}

// ---------- Turbo ----------

function turboQuality() {
  return ultra || QUALITIES.find((q) => q.id === prefs.turboQuality) || QUALITIES[1];
}

// ---------- Turbo Ultra ----------
// The whole screen becomes the Mac: MiniLink goes full screen with nothing around the picture, the
// Mac's display switches to this screen's size (see ultraQuality), and every key goes to the Mac,
// the Windows key and Alt+Tab included. A hotkey (Ctrl+Alt+Enter, unless another app has it) goes
// in and out, from anywhere in Windows.

let ultra = null; // the Ultra quality, while Ultra is on
let ultraBusy = false;
let ultraWasFullscreen = false;

/** The screen's refresh rate, measured over a few frames. */
function refreshRate() {
  return new Promise((resolve) => {
    let first = null;
    let n = 0;
    const tick = (t) => {
      if (first === null) first = t;
      if (++n > 20) resolve(1000 / ((t - first) / 20));
      else requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });
}

function showCurtain(leaving, sub = '') {
  r.ultraSub.textContent = sub;
  r.ultraCurtain.classList.toggle('leaving', leaving);
  r.ultraCurtain.classList.add('show');
}

const hideCurtain = () => r.ultraCurtain.classList.remove('show');

/** Waits until the picture arrives at Ultra's size (or a few seconds pass). */
async function ultraPicture(width) {
  for (let i = 0; i < 40 && turbo?.canvas.width !== width; i++) await new Promise((ok) => setTimeout(ok, 100));
}

export async function enterUltra() {
  if (ultra || ultraBusy) return;
  ultraBusy = true;
  try {
    if (location.hash !== '#screen') location.hash = '#screen';
    showCurtain(false);
    const { getCurrentWindow, currentMonitor } = await import('@tauri-apps/api/window');
    const [mon, hz] = await Promise.all([currentMonitor().catch(() => null), refreshRate()]);
    const scale = mon?.scaleFactor || window.devicePixelRatio || 1;
    const q = ultraQuality({
      width: mon?.size.width || Math.round(window.screen.width * scale),
      height: mon?.size.height || Math.round(window.screen.height * scale),
      scale,
      hz,
    });
    slog(`ultra: this screen is ${q.maxWidth} wide at ${Math.round(hz)} Hz; asking the Mac for ${q.display.width}x${q.display.height}${q.display.retina ? ' Retina' : ''} at ${q.fps} fps`);
    if (store.status?.ssh_connected) {
      const slow = setTimeout(() => (r.ultraSub.textContent = 'Getting the Mac’s display ready, just this once…'), 1500);
      try {
        const d = await invoke('vdisplay_ultra', { width: q.display.width, height: q.display.height });
        if (d.changed) slog('ultra: the virtual display now offers the Ultra mode');
      } catch (e) {
        slog(`ultra: couldn’t prepare the Mac’s display: ${e}`);
      } finally {
        clearTimeout(slow);
        r.ultraSub.textContent = '';
      }
    }
    const w = getCurrentWindow();
    ultraWasFullscreen = await w.isFullscreen();
    if (!ultraWasFullscreen) await w.setFullscreen(true);
    // Above the Windows taskbar too, so it can't cover the Mac's Dock.
    await w.setAlwaysOnTop(true).catch(() => {});
    document.body.classList.add('fullscreen', 'ultra');
    ultra = q;
    if (!prefs.turbo) {
      prefs.turbo = true;
      savePrefs();
      r.turboInput.checked = true;
      updateModeUI();
    }
    if (turbo) turbo.applyQuality(q);
    else reconnectFresh();
    await invoke('ultra_capture', { on: true });
    turbo?.focus();
    await ultraPicture(q.maxWidth);
    hideCurtain();
    r.ultraHint.classList.add('show');
    setTimeout(() => r.ultraHint.classList.remove('show'), 3500);
  } catch (e) {
    slog(`ultra: ${e}`);
    hideCurtain();
  } finally {
    ultraBusy = false;
  }
}

export async function exitUltra() {
  if (!ultra || ultraBusy) return;
  ultraBusy = true;
  try {
    await invoke('ultra_capture', { on: false });
    turbo?.release();
    showCurtain(true);
    r.ultraHint.classList.remove('show');
    ultra = null;
    turbo?.applyQuality(turboQuality());
    const { getCurrentWindow } = await import('@tauri-apps/api/window');
    await getCurrentWindow().setAlwaysOnTop(false).catch(() => {});
    if (!ultraWasFullscreen) {
      await getCurrentWindow().setFullscreen(false);
      document.body.classList.remove('fullscreen');
    }
    document.body.classList.remove('ultra');
    setTimeout(hideCurtain, 260);
    setTimeout(() => turbo?.focus(), 100);
  } finally {
    ultraBusy = false;
  }
}

/** Switches back to Screen Sharing, e.g. to approve Turbo's permissions on the Mac's screen. */
function useScreenSharing() {
  prefs.turbo = false;
  savePrefs();
  r.turboInput.checked = false;
  updateModeUI();
  reconnectFresh();
}

const useScreenSharingBtn = (label = 'Use Screen Sharing instead') => h('button.btn', { onclick: useScreenSharing }, label);

async function connectTurbo() {
  wantConnected = true;
  setState('connecting');
  slog(`── connecting with Turbo (Mac ${store.status?.online ? 'online' : 'offline'}, SSH ${store.status?.ssh_connected ? 'connected' : 'not connected'})`);
  if (!store.status?.ssh_connected) {
    setState('error');
    setOverlay('error', 'Turbo needs Remote Login', 'MiniLink reaches Turbo over SSH. Connect from the Overview tab first.', [
      h('button.btn.primary', { onclick: () => { setState('idle'); connect(); } }, icon('refresh', 14), 'Try again'),
      useScreenSharingBtn(),
    ]);
    return;
  }
  setOverlay('loading', 'Checking Turbo on the Mac…');
  let s;
  try {
    s = await invoke('turbo_status');
  } catch (e) {
    slog(`couldn't check Turbo: ${e}`);
    setState('error');
    setOverlay('error', 'Couldn’t check Turbo on the Mac', String(e), [useScreenSharingBtn()]);
    return;
  }
  slog(`turbo helper: ${s.installed ? 'installed' : 'not installed'}${s.installed && !s.up_to_date ? ' (older version)' : ''}, ${s.running ? 'running' : 'not running'}`);
  if (!s.installed) {
    setState('error');
    setOverlay('screen', 'Set up Turbo on your Mac',
      'Turbo streams the Mac’s screen as hardware-encoded video, much smoother than Screen Sharing. MiniLink builds a small helper app on the Mac (about 30 seconds), then macOS asks you to let it record the screen and control the mouse.',
      [
        h('button.btn.primary', { onclick: async () => { if (await installTurbo()) openTurbo(); } }, icon('zap', 14), 'Set up Turbo'),
        useScreenSharingBtn(),
      ]);
    return;
  }
  if (!s.up_to_date || !s.running) {
    if (!(await installTurbo(s.up_to_date ? 'Starting Turbo on the Mac…' : 'Updating Turbo on the Mac…'))) return;
  }
  openTurbo();
}

/** Builds (if needed) and starts the helper on the Mac. Resolves true when it's running. */
async function installTurbo(message = 'Building Turbo on the Mac…') {
  wantConnected = true;
  setState('connecting');
  setOverlay('loading', message, 'The first time takes about 30 seconds.');
  slog(message);
  try {
    const s = await invoke('turbo_install');
    for (const line of s.log.split('\n').filter(Boolean).slice(-4)) slog(`  mac: ${line}`);
    if (!s.running) throw new Error('the helper didn’t stay running; see the log');
    return true;
  } catch (e) {
    slog(`Turbo setup failed: ${e}`);
    setState('error');
    setOverlay('error', 'Couldn’t set up Turbo', String(e), [
      h('button.btn.primary', { onclick: () => { setState('idle'); connect(); } }, icon('refresh', 14), 'Try again'),
      useScreenSharingBtn(),
    ]);
    return false;
  }
}

function showTurboPermission() {
  setOverlay('error', 'Let Turbo see the screen',
    'On the Mac, open System Settings → Privacy & Security → Screen & System Audio Recording and turn on MiniLink Turbo. macOS may already be asking. Then press Restart Turbo.',
    [
      h('button.btn.primary', { onclick: restartTurbo }, icon('restart', 14), 'Restart Turbo'),
      useScreenSharingBtn('Approve it through Screen Sharing'),
    ]);
}

async function restartTurbo() {
  turbo?.disconnect();
  turbo = null;
  wantConnected = true;
  setState('connecting');
  setOverlay('loading', 'Restarting Turbo on the Mac…');
  slog('restarting the Turbo helper');
  try {
    await invoke('turbo_restart');
  } catch (e) {
    slog(`Turbo restart failed: ${e}`);
    toast(`Couldn’t restart Turbo: ${e}`, 'error', 7000);
  }
  setState('idle');
  connect();
}

async function openTurbo() {
  setOverlay('loading', 'Connecting to Turbo…');
  let url;
  try {
    url = await invoke('turbo_url');
  } catch (e) {
    setState('error');
    setOverlay('error', 'Couldn’t open Turbo', String(e));
    return;
  }
  const v = new TurboViewer(r.canvasHost, { ctrlAsCmd: () => prefs.ctrlAsCmd, scale: prefs.scale, quality: turboQuality(), log: slog });
  turbo = v;
  v.addEventListener('hello', (e) => {
    const m = e.detail;
    slog(`turbo: helper ${m.version}, Screen Recording ${m.screen ? 'allowed' : 'NOT allowed'}, Accessibility ${m.input ? 'allowed' : 'NOT allowed'}${m.width ? `, capturing ${m.width}x${m.height}` : ''}`);
    if (!m.screen) showTurboPermission();
    r.inputHint.hidden = m.input !== false || !m.screen;
  });
  v.addEventListener('status', (e) => {
    slog(`turbo: ${e.detail.message}`);
    if (e.detail.code === 'screen-permission') showTurboPermission();
    else toast(e.detail.message, 'error', 7000);
  });
  v.addEventListener('picture', () => {
    setState('connected');
    setOverlay(null);
    v.focus();
    syncClipboardToMac();
    watchSight();
  });
  v.addEventListener('stats', (e) => {
    const st = e.detail;
    r.turboStats.textContent = `${st.fps} fps · ${st.mbps.toFixed(1)} Mbps`;
    const parts = [`${st.width}×${st.height}`, `decoding ${st.decodeMs.toFixed(1)} ms a frame`];
    if (st.bitrateMbps != null) {
      parts.push(st.bitrateMbps < st.maxMbps - 0.5
        ? `bitrate adapted to ${st.bitrateMbps.toFixed(1)} of ${st.maxMbps.toFixed(0)} Mbps for this link`
        : `bitrate up to ${st.maxMbps.toFixed(0)} Mbps`);
      if (st.rttMs != null) parts.push(`${st.rttMs} ms round trip`);
    }
    parts.push(`smoothing ${st.smoothingMs} ms`);
    r.turboStats.title = parts.join(', ');
  });
  v.addEventListener('close', (e) => {
    const { code, reason } = e.detail;
    slog(`turbo: stream closed (code ${code}${reason ? `, ${reason}` : ''})`);
    v.disconnect();
    if (turbo === v) turbo = null;
    r.turboStats.textContent = '';
    r.inputHint.hidden = true;
    if (!wantConnected) {
      setState('idle');
      setOverlay('idle', 'Screen disconnected', null, [h('button.btn.primary', { onclick: connect }, icon('play', 14), 'Connect')]);
      return;
    }
    setState('error');
    if (code === CLOSE_UNREACHABLE) {
      setOverlay('error', 'Turbo isn’t answering on the Mac', reason || null, [
        h('button.btn.primary', { onclick: restartTurbo }, icon('restart', 14), 'Restart Turbo'),
        useScreenSharingBtn(),
      ]);
    } else {
      setOverlay('error', 'Lost the Turbo stream', 'This happens when the Mac restarts, sleeps, or the network drops.', [
        h('button.btn.primary', { onclick: () => { setState('idle'); connect(); } }, icon('refresh', 14), 'Reconnect'),
      ]);
    }
  });
  v.connect(url);
}

/** Shows the toolbar controls for the current mode. */
function updateModeUI() {
  r.vncQuality.hidden = prefs.turbo;
  r.turboQuality.hidden = !prefs.turbo;
  r.turboStats.hidden = !prefs.turbo;
}

async function wakeDisplay(announce = false) {
  if (!store.status?.ssh_connected) {
    if (announce) toast('Waking the display needs Remote Login. Try moving the mouse over the screen instead.', 'info');
    return;
  }
  try {
    await invoke('wake_display');
    slog('sent wake-up to the Mac’s display (caffeinate -u in the login session)');
    if (announce) toast('Sent a wake-up to the Mac’s display', 'success');
  } catch (e) {
    slog(`wake-up failed: ${e}`);
    if (announce) toast(`Couldn’t wake the display: ${e}`, 'error');
  }
}

/** True if a sample of the picture is all (near) black. */
function looksBlack() {
  const canvas = r.canvasHost.querySelector('canvas');
  if (!canvas || !canvas.width || !canvas.height) return false;
  try {
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    for (let i = 1; i < 8; i++) {
      for (let j = 1; j < 8; j++) {
        const px = ctx.getImageData(Math.floor((canvas.width * i) / 8), Math.floor((canvas.height * j) / 8), 1, 1).data;
        if (px[0] > 12 || px[1] > 12 || px[2] > 12) return false;
      }
    }
    return true;
  } catch {
    return false;
  }
}

async function checkForBlack(retried = false) {
  if (!rfb || state !== 'connected') return;
  const black = looksBlack();
  slog(`black-screen check${retried ? ' (after wake-up)' : ''}: ${black ? 'black' : 'picture OK'}`);
  if (!black) {
    r.blackHint.hidden = true;
    // Remember the format that produced a picture so next time starts there.
    if (FORMAT_FALLBACK && prefs.format !== format) {
      prefs.format = format;
      savePrefs();
      r.formatSelect.value = format;
    }
    return;
  }
  if (!retried) {
    // One more nudge before bothering the user; the first wake-up can race the connection.
    await wakeDisplay();
    blackCheck = setTimeout(() => checkForBlack(true), 3000);
    return;
  }
  // Still black: step down to the next simpler picture format, if any is left to try.
  const next = FORMAT_FALLBACK
    && FORMATS.slice(FORMATS.findIndex((f) => f.id === format) + 1).find((f) => !triedFormats.includes(f.id));
  if (next) {
    nextFormat = next.id;
    rfb.disconnect();
    return;
  }
  // The lock-screen hint explains a black picture better, so don't stack this one on top of it.
  if (r.lockHint.hidden) r.blackHint.hidden = false;
}

async function isLocked() {
  if (!store.status?.ssh_connected) return null;
  try {
    return await invoke('screen_locked');
  } catch (e) {
    slog(`couldn't check the lock state: ${e}`);
    return null;
  }
}

/** Shows the unlock hint when the Mac's session is locked. */
async function checkLock() {
  const locked = await isLocked();
  if (locked === null) return;
  slog(`Mac session is ${locked ? 'LOCKED (lock screen showing)' : 'unlocked'}`);
  if (locked && rfb) {
    r.blackHint.hidden = true;
    r.lockHint.hidden = false;
  }
}

const SHIFTED = '~!@#$%^&*()_+{}|:"<>?';

// Keys the phone keyboard bar sends, as X11 keysyms for Screen Sharing.
const KEYSYM = {
  Escape: 0xff1b, Tab: 0xff09, ArrowLeft: 0xff51, ArrowUp: 0xff52, ArrowRight: 0xff53, ArrowDown: 0xff54,
  Backspace: 0xff08, Enter: 0xff0d, Delete: 0xffff, MetaLeft: XK.Super_L, AltLeft: XK.Alt_L,
  ControlLeft: XK.Control_L, ShiftLeft: XK.Shift_L,
};

/** The phone keyboard's way into whichever viewer is showing the Mac. */
function keyTarget() {
  if (turbo) return { pressKey: (code, mods) => turbo.pressKey(code, mods), typeText: (text, mods) => turbo.typeText(text, mods) };
  if (!rfb) return null;
  const tap = (sym, code, mods) => {
    for (const m of mods) rfb.sendKey(KEYSYM[m], m, true);
    rfb.sendKey(sym, code, true);
    rfb.sendKey(sym, code, false);
    for (const m of [...mods].reverse()) rfb.sendKey(KEYSYM[m], m, false);
  };
  return {
    pressKey: (code, mods) => KEYSYM[code] && tap(KEYSYM[code], code, mods),
    typeText: (text, mods) => {
      for (const ch of plainText(text)) {
        const cp = ch.codePointAt(0);
        const sym = ch === '\n' ? KEYSYM.Enter : (cp >= 0x20 && cp <= 0x7e) || (cp >= 0xa0 && cp <= 0xff) ? cp : 0x01000000 + cp;
        tap(sym, keyFor(ch)?.code ?? null, keyFor(ch)?.shift ? [...mods, 'ShiftLeft'] : mods);
      }
      return [];
    },
  };
}
const sleep = (ms) => new Promise((res) => setTimeout(res, ms));

/** Types text as key presses, the way a keyboard would. */
async function typeText(text) {
  for (const ch of text) {
    const cp = ch.codePointAt(0);
    const keysym = (cp >= 0x20 && cp <= 0x7e) || (cp >= 0xa0 && cp <= 0xff) ? cp : 0x01000000 + cp;
    const shift = /[A-Z]/.test(ch) || SHIFTED.includes(ch);
    if (shift) rfb.sendKey(XK.Shift_L, 'ShiftLeft', true);
    rfb.sendKey(keysym, null, true);
    rfb.sendKey(keysym, null, false);
    if (shift) rfb.sendKey(XK.Shift_L, 'ShiftLeft', false);
    await sleep(25);
  }
}

/**
 * Unlocks the Mac by typing the saved password into the lock screen (whose password field has
 * focus while locked). Only types after confirming over SSH that the session really is locked,
 * so the password never lands in some other app.
 */
async function unlock() {
  if (turbo) {
    toast('Unlocking types through Screen Sharing. Switch Turbo off, unlock, then switch it back on.', 'info', 7000);
    return;
  }
  if (!rfb) return;
  if (!macPassword) {
    toast('MiniLink doesn’t have your Mac password. Type it into the screen yourself.', 'info');
    return;
  }
  const locked = await isLocked();
  if (locked !== true) {
    toast(locked === false ? 'The Mac isn’t locked.' : 'Couldn’t confirm the Mac is locked, so MiniLink won’t type your password.', 'info');
    r.lockHint.hidden = true;
    return;
  }
  r.lockHint.hidden = true;
  slog(`typing the password into the lock screen (${[...macPassword].length} characters) and pressing Return`);
  await typeText(macPassword);
  rfb.sendKey(0xff0d, 'Enter'); // Return
  await sleep(3000);
  const still = await isLocked();
  slog(`after unlocking: session is ${still ? 'still locked' : still === false ? 'unlocked' : 'unknown'}`);
  if (still) {
    toast('The Mac is still locked. Click into the screen and type your password yourself.', 'error', 7000);
    r.lockHint.hidden = false;
    return;
  }
  toast('Unlocked', 'success');
  // If the picture is still black, start a fresh session now that the desktop is showing.
  await sleep(1500);
  if (rfb && looksBlack()) {
    slog('still black after unlocking; reconnecting');
    reconnectFresh();
  }
}

/** Replaces noVNC's encoding list with a simpler one, for servers whose picture arrives black. */
function installFormat(client, id) {
  const f = FORMATS.find((x) => x.id === id);
  if (!f?.encodings) return;
  client._sendEncodings = function () {
    RFB.messages.clientEncodings(this._sock, [
      ...f.encodings,
      PSEUDO.compressLevel0 + this._compressionLevel,
      PSEUDO.desktopSize, PSEUDO.lastRect, PSEUDO.desktopName, PSEUDO.cursor,
    ]);
  };
}

/** Wraps one of noVNC's internal methods, if it exists. */
function wrap(client, name, fn) {
  const orig = client[name];
  if (typeof orig !== 'function') return;
  client[name] = function (...args) {
    return fn.call(this, orig, args);
  };
}

/**
 * Hooks noVNC's internals to log the session: state changes, framebuffer resizes, pseudo-encoding
 * messages, the first picture rectangles, and internal errors. Returns counters for the sampler.
 */
function installLogging(client) {
  const d = { rects: {}, rectsSinceSample: 0, logged: 0 };
  wrap(client, '_updateConnectionState', function (orig, [s]) {
    slog(`viewer state: ${s}`);
    return orig.call(this, s);
  });
  wrap(client, '_fail', function (orig, [details]) {
    slog(`viewer error: ${details}`);
    return orig.call(this, details);
  });
  wrap(client, '_resize', function (orig, [w, h]) {
    slog(`framebuffer is ${w}x${h}`);
    return orig.call(this, w, h);
  });
  wrap(client, '_handleRect', function (orig, args) {
    const e = this._FBU.encoding;
    const { x, y, width, height } = this._FBU;
    const done = orig.apply(this, args);
    if (done && !(e in ENC_NAMES)) slog(`mac sent ${encName(e)} ${x},${y} ${width}x${height}`);
    return done;
  });
  wrap(client, '_handleDataRect', function (orig, args) {
    const { encoding: e, x, y, width, height } = this._FBU;
    const done = orig.apply(this, args);
    if (done) {
      const name = encName(e);
      d.rects[name] = (d.rects[name] || 0) + 1;
      d.rectsSinceSample++;
      if (d.logged < 25) {
        d.logged++;
        slog(`picture update ${d.logged}: ${name} at ${x},${y} size ${width}x${height}`);
        if (d.logged === 25) slog('(further picture updates are counted, not listed)');
      }
    }
    return done;
  });
  wrap(client, '_handleEndOfContinuousUpdates', function (orig, args) {
    slog('mac supports continuous updates; turning them on');
    return orig.apply(this, args);
  });
  return d;
}

/** One-time hook: log the picture formats we ask the Mac for. */
const origClientEncodings = RFB.messages.clientEncodings;
RFB.messages.clientEncodings = function (sock, encs) {
  slog(`asked for formats: ${encs.map(encName).join(', ')}`);
  return origClientEncodings.call(this, sock, encs);
};

/** Brightness of a grid of points on the picture. */
function samplePicture() {
  const canvas = r.canvasHost.querySelector('canvas');
  if (!canvas?.width) return null;
  try {
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    const pts = [];
    for (const fy of [0.01, 1 / 6, 0.5, 5 / 6]) {
      for (const fx of [1 / 6, 0.5, 5 / 6]) {
        pts.push([...ctx.getImageData(Math.floor(canvas.width * fx), Math.floor(canvas.height * fy), 1, 1).data]);
      }
    }
    const lum = pts.map(([pr, pg, pb]) => Math.round(0.299 * pr + 0.587 * pg + 0.114 * pb));
    return {
      size: `${canvas.width}x${canvas.height}`,
      avg: Math.round(lum.reduce((a, b) => a + b, 0) / lum.length),
      max: Math.max(...lum),
      transparent: pts.every((p) => p[3] === 0),
      menuBar: lum.slice(0, 3),
    };
  } catch {
    return null;
  }
}

let sampler = null;
function startSampler() {
  stopSampler();
  const started = Date.now();
  let last = null;
  let lastLogged = 0;
  sampler = setInterval(() => {
    if (!rfb) return stopSampler();
    const s = samplePicture();
    if (!s) return;
    const now = Date.now();
    const changed = !last || Math.abs(s.avg - last.avg) >= 3 || s.max !== last.max || s.transparent !== last.transparent || s.size !== last.size;
    // Every half second for the first 20s (where flicker happens), then on change or every 10s.
    const due = now - started < 20000 ? changed || now - lastLogged > 2000 : changed || now - lastLogged > 10000;
    if (due) {
      const look = s.transparent ? 'nothing drawn yet' : s.max <= 12 ? 'black' : s.avg < 40 ? 'very dark' : 'picture';
      slog(`picture check: ${look} (avg brightness ${s.avg}, brightest ${s.max}, menu bar ${s.menuBar.join('/')}), ${s.size}, ${diag?.rectsSinceSample ?? 0} updates since last check`);
      if (diag) diag.rectsSinceSample = 0;
      lastLogged = now;
    }
    last = s;
  }, 500);
}
function stopSampler() {
  clearInterval(sampler);
  sampler = null;
}

function toggleLog(show) {
  r.logPanel.hidden = !show;
  r.logBtn.classList.toggle('active', show);
  r.logPanel.parentElement?.classList.toggle('log-open', show);
  if (show) {
    r.logText.textContent = logLines().join('\n') + (logLines().length ? '\n' : '');
    r.logText.scrollTop = r.logText.scrollHeight;
  }
}

/** Copies the screen log plus a fresh snapshot from the Mac, ready to paste for troubleshooting. */
async function copyLog() {
  const st = store.status?.stats;
  const c = rfb;
  const s = samplePicture();
  r.copyLogBtn.disabled = true;
  r.copyLogBtn.replaceChildren(h('span.spinner.sm'), 'Gathering Mac details…');
  let mac = '(not connected over SSH, so no Mac details)';
  if (store.status?.ssh_connected) {
    try {
      mac = await invoke('screen_diagnostics');
    } catch (e) {
      mac = `(couldn't gather Mac details: ${e})`;
    }
  }
  const dump = [
    `MiniLink screen log, copied ${new Date().toString()}`,
    `Mac: ${st?.name || store.status?.host || '?'} · ${st?.os || '?'} ${st?.build ? `(${st.build})` : ''} · ${st?.chip || st?.model || ''}`,
    `Screen tab now: ${state}${c ? `, RFB ${c._rfbVersion}, auth ${c._rfbAuthScheme}, ${c._fbWidth}x${c._fbHeight}` : ''}`,
    `Picture now: ${s ? `avg brightness ${s.avg}, brightest ${s.max}${s.transparent ? ', nothing drawn' : ''}, ${s.size}` : 'no picture'}`,
    `Picture updates this session: ${JSON.stringify(diag?.rects || {})}`,
    '',
    '== Screen tab timeline',
    ...logLines(),
    '',
    '== Mac snapshot',
    mac.trim(),
  ].join('\n');
  try {
    await writeText(dump);
    toast(`Screen log copied (${dump.split('\n').length} lines). Paste it into the chat.`, 'success');
  } catch (e) {
    toast(`Couldn’t copy: ${e}`, 'error');
  } finally {
    r.copyLogBtn.disabled = false;
    r.copyLogBtn.replaceChildren(icon('copy', 14), 'Copy log');
  }
}

/** Creates a virtual monitor on the Mac; the displays-changed event then reconnects us to it. */
async function addVirtualDisplay() {
  r.blackHint.hidden = true;
  setOverlay('loading', 'Adding a virtual display to the Mac…', 'This takes a few seconds.');
  const s = await enableVirtualDisplay();
  if (!s?.running) {
    setOverlay(null);
    r.blackHint.hidden = false;
  }
}

/** Starts a fresh screen session, e.g. after the Mac's displays or Screen Sharing restarted. */
function reconnectFresh() {
  triedFormats = [];
  if (turbo) {
    turbo.disconnect();
    turbo = null;
    setState('idle');
    connect();
  } else if (rfb) {
    nextFormat = prefs.format;
    rfb.disconnect();
  } else if (wantConnected || visible) {
    setState('idle');
    connect();
  }
}

async function restartScreenSharing() {
  setOverlay('loading', 'Restarting Screen Sharing on the Mac…');
  slog('restarting Screen Sharing (asked from the Keys menu)');
  try {
    await invoke('restart_screen_sharing');
    slog('Screen Sharing restarted and answering again');
    toast('Screen Sharing restarted', 'success');
  } catch (e) {
    slog(`Screen Sharing restart failed: ${e}`);
    toast(`Couldn’t restart Screen Sharing: ${e}`, 'error', 7000);
  }
  reconnectFresh();
}

async function enableAndConnect() {
  setOverlay('loading', 'Turning on Screen Sharing…');
  try {
    await invoke('enable_screen_sharing');
    setState('idle');
    connect();
  } catch (e) {
    setState('error');
    setOverlay('error', 'Couldn’t turn on Screen Sharing', String(e), [h('button.btn', { onclick: () => { setState('idle'); connect(); } }, 'Try again')]);
  }
}

export function disconnect() {
  wantConnected = false;
  if (turbo) {
    turbo.disconnect();
    turbo = null;
    r.turboStats.textContent = '';
    r.inputHint.hidden = true;
    setState('idle');
    setOverlay('idle', 'Screen disconnected', null, [h('button.btn.primary', { onclick: connect }, icon('play', 14), 'Connect')]);
  }
  if (rfb) {
    try { rfb.disconnect(); } catch { /* already closed */ }
  }
}

/** Optionally sends Windows' Ctrl as the Mac's Command key, so Ctrl+C/Ctrl+V work as expected. */
function installKeyRemap(client) {
  const kb = client._keyboard;
  if (!kb || typeof client._handleKeyEvent !== 'function') return;
  kb.onkeyevent = (keysym, code, down, numlock, capslock) => {
    if (prefs.ctrlAsCmd) {
      if (keysym === XK.Control_L) { keysym = XK.Super_L; code = 'MetaLeft'; }
      else if (keysym === XK.Control_R) { keysym = XK.Super_R; code = 'MetaRight'; }
    }
    client._handleKeyEvent(keysym, code, down, numlock, capslock);
  };
}

/** Pushes the PC clipboard to the Mac (over SSH when possible for full Unicode, else over VNC). */
async function syncClipboardToMac(force = false) {
  if ((!rfb && !turbo) || (!prefs.syncClipboard && !force)) return;
  let text;
  try { text = await readText(); } catch { return; }
  if (!text || (!force && text === lastClipSent)) return;
  lastClipSent = text;
  lastClipFromMac = text;
  if (store.status?.ssh_connected) {
    try { await invoke('clipboard_to_mac', { text }); } catch { rfb?.clipboardPasteFrom(text); }
  } else {
    rfb?.clipboardPasteFrom(text);
  }
  if (force) toast(`Clipboard on ${here} copied to the Mac. Press ⌘V there to paste.`, 'success');
}

async function pullClipboardFromMac() {
  const text = await macToPc();
  if (text) {
    lastClipFromMac = text;
    lastClipSent = text;
  }
}

export function mountScreen(el) {
  r.root = el;
  r.title = h('h1', 'Screen');
  r.connectBtn = h('button.btn.sm', { onclick: () => (rfb || turbo || state === 'connecting' ? disconnect() : connect()) });
  r.canvasHost = h('div.vnc-host');
  r.overlay = h('div.vnc-overlay');
  r.logText = h('pre.screen-log-text');
  r.copyLogBtn = h('button.btn.sm.primary', { onclick: copyLog }, icon('copy', 14), 'Copy log');
  r.logPanel = h('div.screen-log', { hidden: true },
    h('div.screen-log-head',
      h('span.screen-log-title', icon('info', 14), 'Screen log'),
      h('span.small.muted', 'Records each step while you connect. Copy log also grabs details from the Mac.'),
      h('div.spacer'),
      r.copyLogBtn,
      h('button.btn.sm.ghost', { onclick: clearLog }, 'Clear'),
      h('button.icon-btn', { title: 'Close', onclick: () => toggleLog(false) }, icon('x', 14)),
    ),
    r.logText,
  );
  r.logBtn = h('button.btn.sm', { title: 'Show the screen log', onclick: () => toggleLog(r.logPanel.hidden) }, icon('info', 14), 'Log');
  onLog((line) => {
    if (line === null) {
      r.logText.textContent = '';
      return;
    }
    const nearBottom = r.logText.scrollHeight - r.logText.scrollTop - r.logText.clientHeight < 40;
    r.logText.append(line + '\n');
    if (nearBottom) r.logText.scrollTop = r.logText.scrollHeight;
  });
  listen('vnc-log', (e) => slog(`bridge: ${e.payload}`));
  listen('ultra-toggle', () => (ultra ? exitUltra() : enterUltra()));
  listen('ultra-key', (e) => turbo?.sendKey(e.payload.code, e.payload.down, e.payload.repeat));
  r.ultraSub = h('div.ultra-sub');
  r.ultraCurtain = h('div.ultra-curtain',
    h('div.ultra-mark', h('span', 'TURBO'), h('span.ultra-word', 'ULTRA')),
    h('div.ultra-line'),
    r.ultraSub,
  );
  r.ultraHint = h('div.ultra-hint');
  document.body.append(r.ultraCurtain, r.ultraHint);
  r.ultraBtn = h('button.btn.sm.ultra-btn.desk-only', { title: 'Turbo Ultra: your whole screen becomes the Mac', onclick: enterUltra }, icon('zap', 14), 'Ultra');
  invoke('ultra_hotkey').then((key) => {
    // Coming out always works with Ctrl+Alt+Enter, even if no hotkey could be registered.
    const out = (key || 'Ctrl+Alt+Enter').split('+');
    r.ultraHint.replaceChildren(...out.map((k) => h('kbd', k)), h('span', 'to leave Ultra'));
    if (key) r.ultraBtn.title = `Turbo Ultra: your whole screen becomes the Mac (${key}, from anywhere)`;
  }).catch(() => {});

  r.lockHint = h('div.black-hint', { hidden: true },
    icon('shield', 18),
    h('div',
      h('div.black-hint-title', 'Your Mac is locked'),
      h('div.small.muted', 'macOS doesn’t let Screen Sharing show a locked session to other viewers, so the picture stays black until it’s unlocked.'),
    ),
    h('div.row-gap',
      h('button.btn.sm.primary', { onclick: unlock }, icon('shield', 14), 'Unlock with my password'),
      h('button.btn.sm.ghost', { onclick: () => (r.lockHint.hidden = true) }, 'Dismiss'),
    ),
  );

  r.inputHint = h('div.black-hint', { hidden: true },
    icon('keyboard', 18),
    h('div',
      h('div.black-hint-title', 'Mouse and keyboard need one more permission'),
      h('div.small.muted', 'On the Mac, open System Settings → Privacy & Security → Device Control and Data Access (called Accessibility on older macOS) and turn on MiniLink Turbo, then restart Turbo.'),
    ),
    h('div.row-gap',
      h('button.btn.sm.primary', { onclick: restartTurbo }, icon('restart', 14), 'Restart Turbo'),
      h('button.btn.sm.ghost', { onclick: () => (r.inputHint.hidden = true) }, 'Dismiss'),
    ),
  );

  r.blackHint = h('div.black-hint', { hidden: true },
    icon('info', 18),
    h('div',
      h('div.black-hint-title', 'Still only seeing black'),
      h('div.small.muted', 'MiniLink tried every picture format and the Mac keeps sending black. That usually means no monitor is plugged in. MiniLink can add a virtual monitor to the Mac (or use an HDMI dummy plug).'),
    ),
    h('div.row-gap',
      h('button.btn.sm.primary', { onclick: addVirtualDisplay }, icon('screen', 14), 'Add a virtual display'),
      h('button.btn.sm', {
        onclick: async () => {
          r.blackHint.hidden = true;
          await wakeDisplay(true);
          blackCheck = setTimeout(() => checkForBlack(true), 3000);
        },
      }, icon('sun', 14), 'Wake display'),
      h('button.btn.sm', { onclick: copyLog }, icon('copy', 14), 'Copy log'),
      h('button.btn.sm.ghost', { onclick: () => (r.blackHint.hidden = true) }, 'Dismiss'),
    ),
  );
  const quality = h('input.range', { type: 'range', min: 0, max: 9, value: prefs.quality, title: 'Image quality' });
  quality.addEventListener('change', () => {
    prefs.quality = Number(quality.value);
    savePrefs();
    if (rfb) rfb.qualityLevel = prefs.quality;
  });
  r.vncQuality = h('label.quality', h('span.small.muted', 'Quality'), quality);
  const turboSelect = h('select.select', { title: 'Turbo picture quality and frame rate' },
    QUALITIES.map((q) => h('option', { value: q.id, selected: q.id === turboQuality().id }, `${q.label} · ${q.fps} fps`)));
  turboSelect.addEventListener('change', () => {
    prefs.turboQuality = turboSelect.value;
    savePrefs();
    turbo?.applyQuality(turboQuality());
  });
  r.turboQuality = h('label.quality', h('span.small.muted', 'Quality'), turboSelect);
  r.turboStats = h('span.small.muted.turbo-stats');
  r.phoneKbd = phoneKeyboard(keyTarget);
  const turboToggle = toggle('Turbo', 'turbo', () => {
    updateModeUI();
    if (rfb || turbo || wantConnected) reconnectFresh();
  });
  turboToggle.title = 'Stream the screen with MiniLink Turbo (hardware video) instead of macOS Screen Sharing';
  r.turboInput = turboToggle.querySelector('input');

  r.formatSelect = h('select.select', { title: 'Picture format. MiniLink switches automatically if the picture arrives black.' },
    FORMATS.map((f) => h('option', { value: f.id, selected: f.id === prefs.format }, f.label)));
  r.formatSelect.addEventListener('change', () => {
    prefs.format = r.formatSelect.value;
    savePrefs();
    if (rfb) {
      triedFormats = [];
      nextFormat = prefs.format;
      rfb.disconnect();
    }
  });

  el.replaceChildren(
    h('header.view-head.compact',
      h('div', r.title),
      h('div.toolbar',
        r.connectBtn,
        h('div.tb-sep'),
        turboToggle,
        r.phoneKbd.button,
        deskOnly(toggle('Fit to window', 'scale', (v) => { if (rfb) { rfb.scaleViewport = v; rfb.clipViewport = !v; } turbo?.setScale(v); })),
        deskOnly(toggle('Ctrl = ⌘', 'ctrlAsCmd')),
        deskOnly(toggle('Sync clipboard', 'syncClipboard')),
        h('div.tb-sep.desk-only'),
        dropdown([icon('keyboard', 14), 'Keys'], [
          h('button.menu-item', { onclick: () => wakeDisplay(true) }, h('span', 'Wake display'), icon('sun', 14)),
          h('button.menu-item', { onclick: restartScreenSharing }, h('span', 'Restart Screen Sharing'), icon('restart', 14)),
          h('button.menu-item', { onclick: restartTurbo }, h('span', 'Restart Turbo'), icon('zap', 14)),
          h('button.menu-item', { onclick: unlock }, h('span', 'Unlock with my password'), icon('shield', 14)),
          h('div.menu-sep'),
          ...combos.map((c) =>
            h('button.menu-item', { onclick: () => sendCombo(c.keys) }, h('span', c.label), h('kbd', c.hint)),
          ),
        ]),
        dropdown([icon('clipboard', 14), 'Clipboard'], [
          h('button.menu-item', { onclick: () => syncClipboardToMac(true) }, icon('upload', 14), `Send the clipboard on ${here} to the Mac`),
          h('button.menu-item', { onclick: pullClipboardFromMac }, icon('download', 14), `Copy the Mac clipboard to ${here}`),
        ]),
        FORMAT_FALLBACK ? h('label.quality', h('span.small.muted', 'Format'), r.formatSelect) : null,
        r.vncQuality,
        r.turboQuality,
        r.turboStats,
        deskOnly(r.logBtn),
        onMac ? h('button.btn.sm', { title: 'Open the Mac in Apple’s Screen Sharing app, the smoothest viewer on a Mac', onclick: openScreenSharingApp }, icon('screen', 14), 'Screen Sharing app') : null,
        h('button.btn.sm.icon-only.desk-only', { title: 'Full screen (F11)', onclick: toggleFullscreen }, icon('maximize', 14)),
        r.ultraBtn,
      ),
    ),
    h('div.vnc-stage', r.canvasHost, r.overlay, r.blackHint, r.lockHint, r.inputHint, r.logPanel, r.phoneKbd.bar),
  );
  updateModeUI();
  setState('idle');
  setOverlay('idle', 'See and control your Mac', prefs.turbo ? 'Streams your Mac mini’s screen with MiniLink Turbo.' : 'Connects to macOS Screen Sharing on your Mac mini.', [h('button.btn.primary', { onclick: connect }, icon('play', 14), 'Connect')]);

  window.addEventListener('minilink:displays-changed', () => {
    // Screen Sharing just restarted on the Mac; give it a moment, then start a fresh session.
    // (Turbo follows display changes by itself.)
    if (!turbo) setTimeout(reconnectFresh, 1500);
  });
  window.addEventListener('focus', () => visible && syncClipboardToMac());
  document.addEventListener('visibilitychange', watchSight);
  r.canvasHost.addEventListener('mouseenter', () => syncClipboardToMac());
  window.addEventListener('keydown', (e) => {
    if (e.key === 'F11' && visible) {
      e.preventDefault();
      toggleFullscreen();
    }
  });

  // Reconnect automatically when the Mac comes back after a restart.
  let wasOnline = null;
  subscribe((s) => {
    if (wasOnline === false && s.online && visible && wantConnected && !rfb && !turbo) setTimeout(connect, 4000);
    wasOnline = s.online;
  });
}

/** On a Mac: opens the Mac mini in Apple's Screen Sharing app, through MiniLink's connection. */
async function openScreenSharingApp() {
  try {
    await invoke('open_screen_sharing_app');
    slog('opened Apple’s Screen Sharing app on a local port MiniLink forwards to the Mac');
    toast('Opening Screen Sharing. Sign in with your Mac username and password there.', 'success', 6000);
  } catch (e) {
    toast(`Couldn’t open Screen Sharing: ${e}`, 'error');
  }
}

async function toggleFullscreen() {
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  const w = getCurrentWindow();
  const fs = await w.isFullscreen();
  await w.setFullscreen(!fs);
  document.body.classList.toggle('fullscreen', !fs);
  setTimeout(() => (turbo || rfb)?.focus(), 100);
}

export function showScreen() {
  visible = true;
  if (!rfb && !turbo && state === 'idle' && store.status?.online) connect();
  else (turbo || rfb)?.focus();
  watchSight();
}

export function hideScreen() {
  visible = false;
  watchSight();
}

// An open Turbo stream keeps the Mac capturing and encoding, and with "Pause AirDrop while
// streaming" keeps AirDrop paused, so it's closed once the screen has been out of sight (another
// tab, or the window hidden) for a while. Coming back opens it again.
const PARK_AFTER_MS = 30000;
let parkTimer = null;
let parked = false;

function watchSight() {
  const seen = visible && !document.hidden;
  if (seen) {
    clearTimeout(parkTimer);
    parkTimer = null;
    if (parked && !rfb && !turbo && state === 'idle' && store.status?.online) connect();
    parked = false;
  } else if (turbo && !parkTimer) {
    parkTimer = setTimeout(() => {
      parkTimer = null;
      if (!turbo || (visible && !document.hidden)) return;
      slog('turbo: closed the stream while the screen is out of sight');
      turbo.disconnect();
      turbo = null;
      r.turboStats.textContent = '';
      r.inputHint.hidden = true;
      setState('idle');
      setOverlay('idle', 'Screen disconnected', null, [h('button.btn.primary', { onclick: connect }, icon('play', 14), 'Connect')]);
      parked = true;
    }, PARK_AFTER_MS);
  }
}
