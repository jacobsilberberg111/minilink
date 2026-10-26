import { enable as enableAutostart, disable as disableAutostart, isEnabled as autostartEnabled } from '@tauri-apps/plugin-autostart';
import { h, icon, toast, confirm, onMac, here, touch } from './ui.js';
import { invoke, loadSettings, store } from './store.js';
import { virtualDisplayCard } from './vdisplay.js';
import { turboCard } from './turbocard.js';
import { remoteCard } from './remotecard.js';

let r = {};

function toggleRow(title, detail, input) {
  return h('label.setting-row', h('div', h('div.setting-title', title), h('div.setting-detail', detail)), h('span.tog.big', input, h('span.tog-track')));
}

export function mountSettings(el) {
  r.autostart = h('input', { type: 'checkbox' });
  r.tray = h('input', { type: 'checkbox' });
  r.notify = h('input', { type: 'checkbox' });
  r.conn = h('dl.about');
  r.wol = h('div.mono.small');
  r.key = h('div.mono.small');
  r.vd = virtualDisplayCard();
  r.turbo = turboCard();
  r.remote = remoteCard();

  r.autostart.addEventListener('change', async () => {
    try {
      if (r.autostart.checked) await enableAutostart();
      else await disableAutostart();
      toast(r.autostart.checked ? `MiniLink will start when you sign in (minimized to the ${onMac ? 'menu bar' : 'tray'})` : 'MiniLink won’t start when you sign in', 'success');
    } catch (e) {
      toast(String(e), 'error');
      r.autostart.checked = !r.autostart.checked;
    }
  });
  const savePrefs = () => invoke('update_prefs', { notifications: r.notify.checked, closeToTray: r.tray.checked }).then(loadSettings);
  r.tray.addEventListener('change', savePrefs);
  r.notify.addEventListener('change', savePrefs);

  el.replaceChildren(
    h('header.view-head', h('div', h('h1', 'Settings'), h('div.view-sub', 'MiniLink runs quietly in the tray and checks on your Mac around the clock.'))),
    h('div.settings-grid',
      h('div.card',
        h('div.card-head', h('h2', 'Your Mac'), h('div.row-gap',
          h('button.btn.sm', { onclick: () => (location.hash = '#setup') }, icon('edit', 14), 'Change login'),
        )),
        r.conn,
        h('div.divider'),
        h('div.setting-title', 'Wake-on-LAN addresses'),
        h('div.setting-detail', 'Learned automatically while the Mac is awake. Used by the Wake button.'),
        r.wol,
        h('div.divider'),
        h('div.setting-title', 'SSH identity'),
        h('div.setting-detail', 'MiniLink remembers this fingerprint and warns you if it ever changes.'),
        r.key,
        h('div.divider'),
        h('button.btn.danger.sm', { onclick: forget }, icon('trash', 14), 'Forget this Mac'),
      ),
      h('div.card',
        h('div.card-head', h('h2', touch ? 'This phone' : onMac ? 'This computer' : 'This PC')),
        // A phone app doesn't start at login or hide to a tray.
        touch ? null : toggleRow(onMac ? 'Start at login' : 'Start with Windows', `Launch minimized to the ${onMac ? 'menu bar' : 'tray'} when you sign in, so MiniLink is always watching.`, r.autostart),
        touch ? null : toggleRow('Keep running when closed', 'Closing the window hides it to the tray instead of quitting.', r.tray),
        toggleRow('Notifications', 'Tell me when the Mac goes offline, comes back, or runs low on space.', r.notify),
        touch ? null : h('div.divider'),
        touch ? null : h('div.setting-title', 'Command-line setup script'),
        touch ? null : h('div.setting-detail', h('span', 'Prefer the Mac’s Terminal? Run the bundled ', h('code', 'mac/setup-mac.sh'), ' on the Mac to turn on sharing and always-on power settings in one go.')),
      ),
      r.remote,
      r.turbo,
      r.vd,
    ),
  );
}

async function forget() {
  if (!(await confirm('Forget this Mac?', `MiniLink will delete the saved address, username and password from ${here}. Nothing changes on the Mac.`, 'Forget', true))) return;
  await invoke('forget');
  await loadSettings();
  location.hash = '#setup';
}

export async function showSettings() {
  const s = await loadSettings();
  const st = store.status;
  r.tray.checked = s.close_to_tray;
  r.notify.checked = s.notifications;
  if (!touch) {
    try { r.autostart.checked = await autostartEnabled(); } catch { r.autostart.checked = false; }
  }
  const row = (k, v) => [h('dt', k), h('dd', v || '—')];
  r.conn.replaceChildren(
    ...row('Address', s.host),
    ...row('Last IP', s.last_ip),
    ...row('Username', s.username),
    ...row('Password', s.has_password ? (s.remember_password ? (onMac ? 'Saved in your Keychain' : 'Saved in Windows Credential Manager') : 'Kept in memory until you quit') : 'Not set'),
    ...row('SSH', st?.ssh_connected ? 'Connected' : st?.ssh_port_open ? 'Available' : 'Not reachable'),
    ...row('Screen Sharing', st?.vnc_port_open ? 'Available' : 'Not reachable'),
  );
  r.wol.textContent = s.mac_addresses.length ? s.mac_addresses.join('\n') : 'None yet';
  r.key.textContent = s.host_key || 'Not connected yet';
  r.vd.refresh();
  r.turbo.refresh();
  r.remote.refresh();
}
