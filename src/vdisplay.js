// MiniLink's virtual display: a virtual monitor created on the Mac so a Mac with no monitor
// attached has a desktop for Screen Sharing to show. Used by Settings and the Screen tab.

import { h, icon, toast } from './ui.js';
import { invoke, store } from './store.js';

export const SIZES = [
  [1280, 720],
  [1600, 900],
  [1920, 1080],
  [2560, 1440],
];

const SIZE_KEY = 'minilink.vdisplaySize';
const AUTO_KEY = 'minilink.vdisplayAuto';

/**
 * Whether the Screen tab turns the virtual display on by itself. Off by default: on macOS 27,
 * Screen Sharing can show black when a virtual display is the main screen.
 */
export function autoVirtualDisplay() {
  try { return localStorage.getItem(AUTO_KEY) === 'on'; } catch { return false; }
}

function setAutoVirtualDisplay(on) {
  try { localStorage.setItem(AUTO_KEY, on ? 'on' : 'off'); } catch { /* private mode */ }
}

/** Tells the Screen tab the Mac's displays changed, so it reconnects to see the new one. */
function announceDisplaysChanged() {
  window.dispatchEvent(new CustomEvent('minilink:displays-changed'));
}

export function savedSize() {
  try {
    const [w, h] = JSON.parse(localStorage.getItem(SIZE_KEY) || '[1920,1080]');
    if (SIZES.some(([sw, sh]) => sw === w && sh === h)) return [w, h];
  } catch { /* fall through to the default */ }
  return [1920, 1080];
}

function saveSize(size) {
  try { localStorage.setItem(SIZE_KEY, JSON.stringify(size)); } catch { /* private mode */ }
}

/** Last error line the Mac's script logged, if any. */
export function logError(log) {
  return (log || '').split('\n').reverse().find((l) => l.includes('ERROR'))?.replace(/^\S+\s+ERROR\s*/, '') || null;
}

/** Turns the virtual display on (or changes its size). Resolves with the Mac's status, or null. */
export async function enableVirtualDisplay(size = savedSize()) {
  if (!store.status?.ssh_connected) {
    toast('The virtual display needs Remote Login to be on and connected.', 'error');
    return null;
  }
  saveSize(size);
  try {
    const s = await invoke('vdisplay_enable', { width: size[0], height: size[1] });
    const problem = logError(s.log);
    if (s.running && !problem) {
      toast(`Virtual display on at ${size[0]}×${size[1]}`, 'success');
      announceDisplaysChanged();
    } else toast(`The Mac couldn’t create the display${problem ? `: ${problem}` : '. See Settings → Virtual display for details.'}`, 'error', 8000);
    return s;
  } catch (e) {
    toast(`Couldn’t set up the virtual display: ${e}`, 'error', 8000);
    return null;
  }
}

let screenSharingRestarted = false;

/**
 * Makes sure the virtual display is running before the Screen tab connects. Screen Sharing only
 * picks up a display that existed when it started, so it's restarted the first time each session
 * (turning the display on restarts it too). Quiet on success; never throws.
 */
export async function ensureVirtualDisplay(log = () => {}) {
  if (!autoVirtualDisplay()) {
    log('virtual display: automatic turn-on is off (Settings → Virtual display)');
    return;
  }
  if (!store.status?.ssh_connected) {
    log('virtual display: skipped, SSH not connected');
    return;
  }
  try {
    const s = await invoke('vdisplay_status');
    log(`virtual display: ${s.running ? 'running' : s.installed ? 'installed, not running' : 'not installed'}${s.installed && !s.up_to_date ? ' (old version)' : ''}; last line: ${s.log.split('\n').pop() || '(empty)'}`);
    if (s.running && s.up_to_date && !logError(s.log)) {
      if (!screenSharingRestarted) {
        log('restarting Screen Sharing so it picks up the virtual display');
        await invoke('restart_screen_sharing');
        log('Screen Sharing restarted');
      }
    } else {
      const [width, height] = savedSize();
      log(`${s.running && !s.up_to_date ? 'updating the virtual display script and restarting it' : 'turning the virtual display on'} at ${width}x${height} (this also restarts Screen Sharing)`);
      const on = await invoke('vdisplay_enable', { width, height });
      for (const line of on.log.split('\n').filter(Boolean)) log(`  mac: ${line}`);
      const problem = logError(on.log);
      if (!on.running || problem) {
        toast(`The Mac couldn’t create the virtual display${problem ? `: ${problem}` : ''}`, 'error', 8000);
        return;
      }
    }
    screenSharingRestarted = true;
  } catch (e) {
    log(`virtual display step failed: ${e}`);
    toast(`Virtual display: ${e}`, 'error', 8000);
  }
}

export async function disableVirtualDisplay() {
  try {
    const s = await invoke('vdisplay_disable');
    toast('Virtual display turned off', 'success');
    announceDisplaysChanged();
    return s;
  } catch (e) {
    toast(`Couldn’t turn it off: ${e}`, 'error');
    return null;
  }
}

/** The Settings card. */
export function virtualDisplayCard() {
  const dot = h('span.dot');
  const stateText = h('span', 'Checking…');
  const sizeSelect = h('select.select', {},
    SIZES.map(([w, ht]) => h('option', { value: `${w}x${ht}` }, `${w} × ${ht}`)));
  const onBtn = h('button.btn.sm.primary', {}, icon('screen', 14), 'Turn on');
  const offBtn = h('button.btn.sm', {}, icon('power', 14), 'Turn off');
  const log = h('pre.mono.small.vd-log', '');
  const auto = h('input', { type: 'checkbox' });
  auto.addEventListener('change', () => setAutoVirtualDisplay(auto.checked));
  const details = h('details.vd-details', h('summary', 'What the Mac reported'), log);

  const render = (s) => {
    const problem = s && logError(s.log);
    const on = s?.running && !problem;
    dot.className = 'dot ' + (on ? 'ok' : problem ? 'bad' : '');
    stateText.textContent = !s
      ? (store.status?.ssh_connected ? 'Unknown' : 'Connect to the Mac to check')
      : on ? 'On' : problem ? `Not working: ${problem}` : s.installed ? 'Installed, not running' : 'Off';
    onBtn.replaceChildren(icon('screen', 14), on ? 'Apply size' : 'Turn on');
    offBtn.replaceChildren(icon('power', 14), 'Turn off');
    offBtn.hidden = !s?.installed;
    log.textContent = s?.log || 'Nothing yet.';
  };

  const busy = async (btn, fn) => {
    onBtn.disabled = offBtn.disabled = true;
    const label = [...btn.childNodes];
    btn.replaceChildren(h('span.spinner.sm'), 'Working…');
    try {
      const s = await fn();
      if (s) render(s);
      else btn.replaceChildren(...label);
    } finally {
      onBtn.disabled = offBtn.disabled = false;
    }
  };

  onBtn.addEventListener('click', () => busy(onBtn, () => enableVirtualDisplay(sizeSelect.value.split('x').map(Number))));
  offBtn.addEventListener('click', () => busy(offBtn, disableVirtualDisplay));

  const card = h('div.card.vd-card',
    h('div.card-head', h('h2', 'Virtual display'), h('div.row-gap', h('span.vd-state', dot, stateText))),
    h('div.setting-detail',
      'A Mac with no monitor plugged in has nothing for Screen Sharing to show, so the Screen tab stays black. ',
      'This creates a virtual monitor on the Mac instead. It’s experimental; an HDMI dummy plug does the same job in hardware.'),
    h('div.row-gap.vd-controls', h('label.quality', h('span.small.muted', 'Size'), sizeSelect), onBtn, offBtn),
    h('label.tog.vd-auto', auto, h('span.tog-track'), h('span', 'Turn on automatically when you open the Screen tab')),
    details,
  );

  card.refresh = async () => {
    const [w, ht] = savedSize();
    sizeSelect.value = `${w}x${ht}`;
    auto.checked = autoVirtualDisplay();
    if (!store.status?.ssh_connected) {
      render(null);
      return;
    }
    try {
      render(await invoke('vdisplay_status'));
    } catch {
      render(null);
    }
  };
  return card;
}
