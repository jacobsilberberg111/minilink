import RFB from '@novnc/novnc';
import { readText, writeText } from '@tauri-apps/plugin-clipboard-manager';
import { h, icon, toast } from './ui.js';
import { invoke, store, subscribe } from './store.js';

// X11 keysyms. macOS Screen Sharing treats Super as the Command key.
const XK = {
  Control_L: 0xffe3, Control_R: 0xffe4, Super_L: 0xffeb, Super_R: 0xffec, Alt_L: 0xffe9, Shift_L: 0xffe1,
  space: 0x20, Tab: 0xff09, Escape: 0xff1b, q: 0x71, w: 0x77, h: 0x68, n: 0x6e, '3': 0x33, '4': 0x34, '5': 0x35, F3: 0xffc0,
};

const PREFS_KEY = 'minilink.screen';
const prefs = Object.assign({ scale: true, ctrlAsCmd: true, quality: 6, syncClipboard: true }, safeLoad());

function safeLoad() {
  try { return JSON.parse(localStorage.getItem(PREFS_KEY) || '{}'); } catch { return {}; }
}
function savePrefs() {
  try { localStorage.setItem(PREFS_KEY, JSON.stringify(prefs)); } catch { /* private mode */ }
}

let r = {};
let rfb = null;
let state = 'idle'; // idle | connecting | connected | error
let lastClipSent = null;
let lastClipFromMac = null;
let visible = false;
let wantConnected = false;
let blackCheck = null;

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
  if (!rfb) return;
  const syms = keys.map((k) => XK[k]);
  for (const s of syms) rfb.sendKey(s, null, true);
  for (const s of [...syms].reverse()) rfb.sendKey(s, null, false);
  rfb.focus();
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

export async function connect() {
  if (rfb || state === 'connecting') return;
  wantConnected = true;
  setState('connecting');
  setOverlay('loading', 'Connecting to the screen…');
  let info;
  try {
    info = await invoke('vnc_info');
  } catch (e) {
    setState('error');
    setOverlay('error', 'Can’t open the screen', String(e));
    return;
  }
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

  rfb.addEventListener('connect', () => {
    setState('connected');
    setOverlay(null);
    rfb.focus();
    syncClipboardToMac();
    clearTimeout(blackCheck);
    blackCheck = setTimeout(checkForBlack, 5000);
  });
  rfb.addEventListener('disconnect', (e) => {
    const clean = e.detail?.clean;
    rfb = null;
    clearTimeout(blackCheck);
    r.blackHint.hidden = true;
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
  rfb.addEventListener('credentialsrequired', () => {
    rfb.sendCredentials({ username: info.username, password: info.password });
  });
  rfb.addEventListener('securityfailure', (e) => {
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
    r.title.textContent = e.detail?.name || 'Screen';
  });
}

async function wakeDisplay(announce = false) {
  if (!store.status?.ssh_connected) {
    if (announce) toast('Waking the display needs Remote Login. Try moving the mouse over the screen instead.', 'info');
    return;
  }
  try {
    await invoke('wake_display');
    if (announce) toast('Sent a wake-up to the Mac’s display', 'success');
  } catch (e) {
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
  if (!looksBlack()) {
    r.blackHint.hidden = true;
    return;
  }
  if (!retried) {
    // One more nudge before bothering the user; the first wake-up can race the connection.
    await wakeDisplay();
    blackCheck = setTimeout(() => checkForBlack(true), 3000);
    return;
  }
  r.blackHint.hidden = false;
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
  if (!rfb || (!prefs.syncClipboard && !force)) return;
  let text;
  try { text = await readText(); } catch { return; }
  if (!text || (!force && text === lastClipSent)) return;
  lastClipSent = text;
  lastClipFromMac = text;
  if (store.status?.ssh_connected) {
    try { await invoke('clipboard_to_mac', { text }); } catch { rfb?.clipboardPasteFrom(text); }
  } else {
    rfb.clipboardPasteFrom(text);
  }
  if (force) toast('PC clipboard copied to the Mac. Press ⌘V there to paste.', 'success');
}

async function pullClipboardFromMac() {
  try {
    const text = await invoke('clipboard_from_mac');
    await writeText(text);
    lastClipFromMac = text;
    lastClipSent = text;
    toast(text ? 'Mac clipboard copied to this PC' : 'The Mac’s clipboard is empty', 'success');
  } catch (e) {
    toast(`Couldn’t read the Mac clipboard: ${e}`, 'error');
  }
}

export function mountScreen(el) {
  r.root = el;
  r.title = h('h1', 'Screen');
  r.connectBtn = h('button.btn.sm', { onclick: () => (rfb || state === 'connecting' ? disconnect() : connect()) });
  r.canvasHost = h('div.vnc-host');
  r.overlay = h('div.vnc-overlay');
  r.blackHint = h('div.black-hint', { hidden: true },
    icon('info', 18),
    h('div',
      h('div.black-hint-title', 'Only seeing black?'),
      h('div.small.muted', 'The Mac’s display may be asleep. If waking it doesn’t help, macOS may not be drawing a desktop because no monitor is attached. A cheap HDMI “dummy plug” in the Mac’s HDMI port fixes that.'),
    ),
    h('div.row-gap',
      h('button.btn.sm.primary', {
        onclick: async () => {
          r.blackHint.hidden = true;
          await wakeDisplay(true);
          blackCheck = setTimeout(() => checkForBlack(true), 3000);
        },
      }, icon('sun', 14), 'Wake display'),
      h('button.btn.sm.ghost', { onclick: () => (r.blackHint.hidden = true) }, 'Dismiss'),
    ),
  );
  const quality = h('input.range', { type: 'range', min: 0, max: 9, value: prefs.quality, title: 'Image quality' });
  quality.addEventListener('change', () => {
    prefs.quality = Number(quality.value);
    savePrefs();
    if (rfb) rfb.qualityLevel = prefs.quality;
  });

  el.replaceChildren(
    h('header.view-head.compact',
      h('div', r.title),
      h('div.toolbar',
        r.connectBtn,
        h('div.tb-sep'),
        toggle('Fit to window', 'scale', (v) => { if (rfb) { rfb.scaleViewport = v; rfb.clipViewport = !v; } }),
        toggle('Ctrl = ⌘', 'ctrlAsCmd'),
        toggle('Sync clipboard', 'syncClipboard'),
        h('div.tb-sep'),
        dropdown([icon('keyboard', 14), 'Keys'], [
          h('button.menu-item', { onclick: () => wakeDisplay(true) }, h('span', 'Wake display'), icon('sun', 14)),
          h('div.menu-sep'),
          ...combos.map((c) =>
            h('button.menu-item', { onclick: () => sendCombo(c.keys) }, h('span', c.label), h('kbd', c.hint)),
          ),
        ]),
        dropdown([icon('clipboard', 14), 'Clipboard'], [
          h('button.menu-item', { onclick: () => syncClipboardToMac(true) }, icon('upload', 14), 'Send PC clipboard to Mac'),
          h('button.menu-item', { onclick: pullClipboardFromMac }, icon('download', 14), 'Copy Mac clipboard to PC'),
        ]),
        h('label.quality', h('span.small.muted', 'Quality'), quality),
        h('button.btn.sm.icon-only', { title: 'Full screen (F11)', onclick: toggleFullscreen }, icon('maximize', 14)),
      ),
    ),
    h('div.vnc-stage', r.canvasHost, r.overlay, r.blackHint),
  );
  setState('idle');
  setOverlay('idle', 'See and control your Mac', 'Connects to macOS Screen Sharing on your Mac mini.', [h('button.btn.primary', { onclick: connect }, icon('play', 14), 'Connect')]);

  window.addEventListener('focus', () => visible && syncClipboardToMac());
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
    if (wasOnline === false && s.online && visible && wantConnected && !rfb) setTimeout(connect, 4000);
    wasOnline = s.online;
  });
}

async function toggleFullscreen() {
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  const w = getCurrentWindow();
  const fs = await w.isFullscreen();
  await w.setFullscreen(!fs);
  document.body.classList.toggle('fullscreen', !fs);
  setTimeout(() => rfb?.focus(), 100);
}

export function showScreen() {
  visible = true;
  if (!rfb && state === 'idle' && store.status?.online) connect();
  else rfb?.focus();
}

export function hideScreen() {
  visible = false;
}
