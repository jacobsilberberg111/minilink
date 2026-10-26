import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { Channel } from '@tauri-apps/api/core';
import { h, icon, toast, here, onMac, touch } from './ui.js';
import { invoke, listen, store, subscribe } from './store.js';
import { readText, writeText, pcToMac, macToPc } from './clipboard.js';

let term, fit, r = {};
let sessionId = null;
let opening = false;
let visible = false;
let pending = '';
let writing = false;

const theme = {
  background: '#0b0d10', foreground: '#d7dbe0', cursor: '#5ac8fa', cursorAccent: '#0b0d10',
  selectionBackground: 'rgba(90,200,250,0.28)',
  black: '#1c2128', red: '#ff6b62', green: '#4cd47a', yellow: '#ffc14d', blue: '#5aa9fa', magenta: '#c78bff', cyan: '#5ad6e6', white: '#d7dbe0',
  brightBlack: '#5c6570', brightRed: '#ff8a83', brightGreen: '#6ee597', brightYellow: '#ffd27a', brightBlue: '#82c1ff', brightMagenta: '#d8a8ff', brightCyan: '#86e6f2', brightWhite: '#ffffff',
};

// Keystrokes are batched and sent in order: one write in flight at a time.
async function flush() {
  if (writing || !pending || sessionId == null) return;
  writing = true;
  const data = pending;
  pending = '';
  try {
    await invoke('term_write', { id: sessionId, data });
  } catch {
    /* session ended; term-closed handles the UI */
  } finally {
    writing = false;
    if (pending) flush();
  }
}

function setOverlay(title, body, action) {
  if (!title) {
    r.overlay.hidden = true;
    return;
  }
  r.overlay.hidden = false;
  r.overlay.replaceChildren(h('div.overlay-inner',
    h('div.overlay-ico', icon('terminal', 26)),
    h('h2', title),
    body ? h('p.muted', body) : null,
    action ? h('div.row-gap.center', action) : null,
  ));
}

async function open() {
  if (opening || sessionId != null) return;
  if (!store.status?.ssh_connected) {
    setOverlay('Terminal needs Remote Login',
      store.status?.online ? 'Turn on Remote Login in the Mac’s Sharing settings, then come back.' : 'The Mac is offline right now.',
      h('button.btn', { onclick: () => invoke('refresh') }, icon('refresh', 14), 'Check again'));
    return;
  }
  opening = true;
  setOverlay(null);
  fit.fit();
  const channel = new Channel();
  channel.onmessage = (buf) => term.write(new Uint8Array(buf));
  try {
    sessionId = await invoke('term_open', { cols: term.cols, rows: term.rows, onData: channel });
    r.status.textContent = `${store.status?.username || ''}@${store.status?.stats?.name || store.status?.host || 'mac'}`;
    term.focus();
  } catch (e) {
    setOverlay('Couldn’t open a terminal', String(e), h('button.btn.primary', { onclick: open }, 'Try again'));
  } finally {
    opening = false;
  }
}

/** Copies the terminal selection to the PC clipboard. Shortcuts pass quiet to skip the toast. */
async function copySelection(quiet = false) {
  const sel = term.getSelection();
  if (!sel) {
    if (!quiet) toast('Select some text in the terminal first, then press Copy', 'info');
    term.focus();
    return;
  }
  try {
    await writeText(sel);
    if (!quiet) toast(`Copied to the clipboard on ${here}`, 'success');
  } catch (e) {
    toast(`Couldn’t copy: ${e}`, 'error');
  }
  term.focus();
}

/** Types the PC clipboard into the terminal (as a paste, so the shell doesn't run each line). */
async function pasteFromPc() {
  try {
    const text = await readText();
    if (text) term.paste(text);
    else toast(`The clipboard on ${here} is empty`, 'info');
  } catch {
    toast(`The clipboard on ${here} doesn’t hold any text`, 'info');
  }
  term.focus();
}

async function restart() {
  if (sessionId != null) {
    const id = sessionId;
    sessionId = null;
    await invoke('term_close', { id }).catch(() => {});
  }
  term.reset();
  open();
}

export function mountTerminal(el) {
  r.host = h('div.term-host');
  r.overlay = h('div.term-overlay');
  r.status = h('span.small.muted', '');
  el.replaceChildren(
    h('header.view-head.compact',
      h('div', h('h1', 'Terminal')),
      h('div.toolbar',
        r.status,
        h('div.tb-sep'),
        h('button.btn.sm', { title: `Copy the selected text to ${here} (Ctrl+C with text selected, or right-click a selection)`, onclick: () => copySelection() }, icon('copy', 14), 'Copy'),
        h('button.btn.sm', { title: `Paste the clipboard on ${here} into the terminal (Ctrl+V, or right-click)`, onclick: pasteFromPc }, icon('clipboard', 14), 'Paste'),
        h('div.tb-sep'),
        h('button.btn.sm', { title: `Put the clipboard on ${here} on the Mac’s clipboard, ready for ⌘V or pbpaste`, onclick: pcToMac }, icon('upload', 14), `${onMac || touch ? 'Here' : 'PC'} → Mac`),
        h('button.btn.sm', { title: `Bring the Mac’s clipboard (⌘C or pbcopy) to ${here}`, onclick: macToPc }, icon('download', 14), `Mac → ${onMac || touch ? 'here' : 'PC'}`),
        h('div.tb-sep'),
        h('button.btn.sm', { onclick: restart }, icon('plus', 14), 'New session'),
      ),
    ),
    h('div.term-stage', r.host, r.overlay),
  );

  term = new Terminal({
    fontFamily: '"Cascadia Mono", "Cascadia Code", Consolas, monospace',
    fontSize: 13.5,
    lineHeight: 1.15,
    cursorBlink: true,
    allowProposedApi: false,
    scrollback: 8000,
    theme,
  });
  fit = new FitAddon();
  term.loadAddon(fit);
  term.open(r.host);
  term.onData((d) => {
    pending += d;
    flush();
  });
  term.onResize(({ cols, rows }) => {
    if (sessionId != null) invoke('term_resize', { id: sessionId, cols, rows }).catch(() => {});
  });
  // Copy and paste like Windows Terminal: Ctrl+V (or Ctrl+Shift+V) pastes, Ctrl+Shift+C copies,
  // and Ctrl+C copies when text is selected but still interrupts (^C) when nothing is.
  // Without this, Ctrl+V reaches zsh as "insert next character literally" and garbles the paste.
  term.attachCustomKeyEventHandler((e) => {
    if (e.type !== 'keydown' || !e.ctrlKey || e.altKey || e.metaKey) return true;
    if (e.code === 'KeyV') {
      e.preventDefault(); // stop the browser's own paste so the text isn't pasted twice
      pasteFromPc();
      return false;
    }
    if (e.code === 'KeyC' && (e.shiftKey || term.hasSelection())) {
      e.preventDefault();
      copySelection(true);
      term.clearSelection();
      return false;
    }
    return true;
  });
  // Right-click copies a selection, or pastes when nothing is selected (like Windows Terminal).
  r.host.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    if (term.hasSelection()) {
      copySelection(true);
      term.clearSelection();
    } else {
      pasteFromPc();
    }
  });

  new ResizeObserver(() => visible && fit.fit()).observe(r.host);

  listen('term-closed', (e) => {
    if (e.payload !== sessionId) return;
    sessionId = null;
    term.write('\r\n\x1b[2m[session ended]\x1b[0m\r\n');
    setOverlay('Session ended', 'The shell exited or the connection dropped.', h('button.btn.primary', { onclick: restart }, icon('refresh', 14), 'Start a new session'));
  });

  subscribe((s) => {
    if (visible && sessionId == null && s.ssh_connected && !opening && r.overlay.hidden === false && !r.overlay.textContent.includes('ended')) open();
  });
}

export function showTerminal() {
  visible = true;
  requestAnimationFrame(() => {
    fit.fit();
    if (sessionId == null) open();
    else term.focus();
  });
}

export function hideTerminal() {
  visible = false;
}
