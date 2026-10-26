// The Settings card for remote access: reaching the Mac from anywhere through MiniLink's link.
// Sets it up on the Mac, lists the paired devices and makes invites for new ones.

import { h, icon, toast, confirm } from './ui.js';
import { invoke, loadSettings, store } from './store.js';
import { writeText } from './clipboard.js';

const day = (secs) => new Date(secs * 1000).toLocaleDateString([], { dateStyle: 'medium' });

export function remoteCard() {
  const dot = h('span.dot');
  const stateText = h('span', 'Checking…');
  const setupBtn = h('button.btn.sm.primary', {}, icon('link', 14), 'Set up remote access');
  const inviteBtn = h('button.btn.sm', {}, icon('plus', 14), 'Invite a device');
  const offBtn = h('button.btn.sm.danger', {}, icon('power', 14), 'Turn off');
  const devices = h('div.remote-devices');
  const invitePanel = h('div.remote-invite', { hidden: true });
  const log = h('pre.mono.small.vd-log', '');
  const details = h('details.vd-details', h('summary', 'What the Mac reported'), log);
  let last = null;

  const render = (s) => {
    last = s;
    const st = store.status;
    const mac = s?.mac;
    const on = s?.configured && mac?.running;
    const here = st?.via === 'direct' || st?.via === 'relay'
      ? `you're connected through it now (${st.via === 'relay' ? 'via a relay' : 'direct'}, ${st.rtt_ms} ms)`
      : 'used automatically when the Mac isn’t on the same network as this device';
    dot.className = `dot ${on ? 'ok' : s?.configured ? 'warn' : ''}`;
    stateText.textContent = !s
      ? (st?.ssh_connected ? 'Unknown' : 'Connect to the Mac to check')
      : on ? `On · ${here}`
      : s.configured ? (mac ? 'Set up, but the link isn’t running on the Mac' : 'Set up on this device')
      : mac?.installed ? 'On for other devices; not set up on this one'
      : 'Off';
    setupBtn.replaceChildren(icon('link', 14), s?.configured ? 'Repair' : 'Set up remote access');
    setupBtn.hidden = !!on && mac.up_to_date;
    inviteBtn.hidden = offBtn.hidden = !mac?.installed;
    log.textContent = mac?.log || 'Nothing yet.';
    details.hidden = !mac?.installed;

    const list = mac?.devices || [];
    devices.replaceChildren(...(list.length ? [
      h('div.setting-title', 'Paired devices'),
      ...list.map((d) => {
        const mine = d.id === s.this_device;
        return h('div.remote-device',
          h('div',
            h('div', d.name, mine ? h('span.muted', ' (this device)') : null),
            h('div.small.muted.remote-id', `${d.id.slice(0, 16)}… · paired ${day(d.added)}`)),
          mine ? null : h('button.btn.sm.ghost', { onclick: () => revoke(d) }, icon('trash', 14), 'Remove'),
        );
      }),
    ] : []));
  };

  const busy = async (btn, label, fn) => {
    for (const b of [setupBtn, inviteBtn, offBtn]) b.disabled = true;
    const before = [...btn.childNodes];
    btn.replaceChildren(h('span.spinner.sm'), label);
    try {
      await fn();
    } catch (e) {
      toast(String(e), 'error', 9000);
    } finally {
      btn.replaceChildren(...before);
      for (const b of [setupBtn, inviteBtn, offBtn]) b.disabled = false;
      card.refresh();
    }
  };

  setupBtn.addEventListener('click', () => busy(setupBtn, 'Setting up on the Mac (a few minutes the first time)…', async () => {
    await invoke('remote_setup');
    await loadSettings();
    toast('Remote access is on. MiniLink now reaches the Mac from anywhere.', 'success', 7000);
  }));

  async function revoke(d) {
    if (!(await confirm(`Remove ${d.name}?`, 'It won’t be able to reach the Mac through remote access any more. You can invite it again later.', 'Remove', true))) return;
    try {
      render({ ...last, mac: await invoke('remote_revoke', { id: d.id }) });
      toast(`${d.name} removed`, 'success');
    } catch (e) {
      toast(String(e), 'error');
    }
  }

  inviteBtn.addEventListener('click', () => {
    const name = h('input.input', { placeholder: 'e.g. Work laptop', value: 'Work laptop' });
    const out = h('div');
    const make = h('button.btn.sm.primary', {}, 'Create invite');
    make.addEventListener('click', () => busy(make, 'Creating…', async () => {
      const ticket = await invoke('remote_invite', { name: name.value });
      out.replaceChildren(
        h('pre.mono.small.remote-ticket', ticket),
        h('div.row-gap',
          h('button.btn.sm', { onclick: async () => { await writeText(ticket); toast('Invite copied', 'success'); } }, icon('copy', 14), 'Copy'),
          h('span.small.muted', 'Works once, for 24 hours. In MiniLink on the other device, choose “Join with an invite” and paste it.')),
      );
    }));
    invitePanel.replaceChildren(
      h('div.setting-title', 'Invite a device'),
      h('div.row-gap', name, make, h('button.btn.sm.ghost', { onclick: () => (invitePanel.hidden = true) }, 'Close')),
      out,
    );
    invitePanel.hidden = false;
    name.select();
  });

  offBtn.addEventListener('click', async () => {
    if (!(await confirm('Turn off remote access?', 'MiniLink removes the link from the Mac, and no device will reach it from outside your network until you set it up again.', 'Turn off', true))) return;
    busy(offBtn, 'Turning off…', async () => {
      await invoke('remote_remove');
      await loadSettings();
      toast('Remote access is off', 'success');
    });
  });

  const card = h('div.card.vd-card',
    h('div.card-head', h('h2', 'Remote access'), h('div.row-gap', h('span.vd-state', dot, stateText))),
    h('div.setting-detail',
      'Reach your Mac from anywhere, like Tailscale but built in: no ports to open. Devices connect with their own keys, directly when both networks allow it and through a relay when they don’t, and the Mac only lets in devices you paired. Your Mac login is still needed on top.'),
    h('div.row-gap.vd-controls', setupBtn, inviteBtn, offBtn),
    invitePanel,
    devices,
    details,
  );

  card.refresh = async () => {
    try {
      render(await invoke('remote_status'));
    } catch {
      render(null);
    }
  };
  return card;
}
