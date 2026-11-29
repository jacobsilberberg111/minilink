// The Settings card for MiniLink Turbo: shows whether the helper is installed and running on the
// Mac and what permissions it has, and lets you set it up, restart it or remove it.

import { h, icon, toast, confirm } from './ui.js';
import { invoke, loadSettings, store } from './store.js';

function describe(s) {
  if (!s) return { cls: '', text: store.status?.ssh_connected ? 'Unknown' : 'Connect to the Mac to check' };
  if (!s.installed) return { cls: '', text: s.tools ? 'Not set up' : 'Not set up (the Mac needs Apple’s Command Line Tools)' };
  if (!s.running) return { cls: 'bad', text: 'Installed, not running' };
  if (s.screen === false) return { cls: 'warn', text: 'Waiting for Screen Recording permission on the Mac' };
  if (s.input === false) return { cls: 'warn', text: 'Running; mouse and keyboard need Device Control and Data Access (Accessibility on older macOS)' };
  return { cls: 'ok', text: s.up_to_date ? 'Running' : 'Running an older version (updates when you connect)' };
}

export function turboCard() {
  const dot = h('span.dot');
  const stateText = h('span', 'Checking…');
  const setupBtn = h('button.btn.sm.primary', {}, icon('zap', 14), 'Set up');
  const restartBtn = h('button.btn.sm', {}, icon('restart', 14), 'Restart');
  const removeBtn = h('button.btn.sm.danger', {}, icon('trash', 14), 'Remove from Mac');
  const log = h('pre.mono.small.vd-log', '');
  const quiet = h('input', { type: 'checkbox' });
  const buttons = [setupBtn, restartBtn, removeBtn];

  const render = (s) => {
    const d = describe(s);
    dot.className = `dot ${d.cls}`;
    stateText.textContent = d.text;
    setupBtn.replaceChildren(icon('zap', 14), s?.installed ? 'Update' : 'Set up');
    setupBtn.hidden = !!s && s.installed && s.up_to_date;
    restartBtn.replaceChildren(icon('restart', 14), 'Restart');
    removeBtn.replaceChildren(icon('trash', 14), 'Remove from Mac');
    restartBtn.hidden = removeBtn.hidden = !s?.installed;
    log.textContent = s?.log || 'Nothing yet.';
  };

  const busy = async (btn, label, fn) => {
    for (const b of buttons) b.disabled = true;
    btn.replaceChildren(h('span.spinner.sm'), label);
    try {
      render(await fn());
    } catch (e) {
      toast(String(e), 'error', 8000);
      card.refresh();
    } finally {
      for (const b of buttons) b.disabled = false;
    }
  };

  setupBtn.addEventListener('click', () => busy(setupBtn, 'Building on the Mac…', () => invoke('turbo_install')));
  restartBtn.addEventListener('click', () => busy(restartBtn, 'Restarting…', () => invoke('turbo_restart')));
  removeBtn.addEventListener('click', async () => {
    if (!(await confirm('Remove Turbo from the Mac?', 'MiniLink deletes the Turbo helper app and its background job from the Mac. The Screen tab goes back to Screen Sharing until you set it up again.', 'Remove', true))) return;
    busy(removeBtn, 'Removing…', async () => {
      const s = await invoke('turbo_uninstall');
      toast('Turbo removed from the Mac', 'success');
      return s;
    });
  });

  quiet.addEventListener('change', async () => {
    quiet.disabled = true;
    try {
      await invoke('set_quiet_wifi', { on: quiet.checked });
      await loadSettings();
      toast(quiet.checked ? 'AirDrop and Handoff pause on the Mac while Turbo streams' : 'AirDrop and Handoff stay on while Turbo streams', 'success');
    } catch (e) {
      toast(String(e), 'error', 8000);
      quiet.checked = !!(await loadSettings().catch(() => store.settings))?.quiet_wifi;
    } finally {
      quiet.disabled = false;
    }
  });

  const card = h('div.card.vd-card',
    h('div.card-head', h('h2', 'MiniLink Turbo'), h('div.row-gap', h('span.vd-state', dot, stateText))),
    h('div.setting-detail',
      'A much smoother Screen tab: a small helper app on the Mac streams its screen as hardware-encoded video, the way Parsec does. ',
      'Switch it on with the Turbo toggle in the Screen tab. It needs the Screen Recording and Device Control and Data Access (Accessibility on older macOS) permissions on the Mac.'),
    h('div.row-gap.vd-controls', setupBtn, restartBtn, removeBtn),
    h('label.setting-row',
      h('div',
        h('div.setting-title', 'Pause AirDrop while streaming'),
        h('div.setting-detail', 'About twice a second the Mac’s Wi-Fi steps away for AirDrop, Handoff and Universal Control, which makes the picture arrive in bursts. With this on, MiniLink pauses them while Turbo streams and turns them back on soon after you stop watching. Uses your Mac password.')),
      h('span.tog.big', quiet, h('span.tog-track'))),
    h('details.vd-details', h('summary', 'What the Mac reported'), log),
  );

  card.refresh = async () => {
    quiet.checked = !!store.settings?.quiet_wifi;
    if (!store.status?.ssh_connected) {
      render(null);
      return;
    }
    try {
      render(await invoke('turbo_status'));
    } catch {
      render(null);
    }
  };
  return card;
}
