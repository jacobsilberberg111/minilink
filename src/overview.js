import { h, icon, bytes, rate, duration, ago, toast, confirm, sparkline } from './ui.js';
import { invoke, store, subscribe, macName, remoteNote } from './store.js';

let r = {};
let busy = false;

async function act(label, fn) {
  if (busy) return;
  busy = true;
  try {
    await fn();
  } catch (e) {
    toast(`${label}: ${e}`, 'error', 6000);
  } finally {
    busy = false;
  }
}

export const powerActions = {
  async wake() {
    await act('Wake', async () => {
      await invoke('wake');
      toast('Wake signal sent. Give it a few seconds.', 'success');
    });
  },
  async sleep() {
    if (!(await confirm('Put the Mac to sleep?', 'It wakes up again when you press Wake (needs “Wake for network access”, which MiniLink can turn on).', 'Sleep'))) return;
    await act('Sleep', async () => {
      await invoke('power', { action: 'sleep' });
      toast('Mac is going to sleep', 'success');
    });
  },
  async displayOff() {
    await act('Display off', async () => {
      await invoke('power', { action: 'display_off' });
      toast('Display turned off', 'success');
    });
  },
  async restart() {
    if (!(await confirm('Restart the Mac?', 'Open apps will be asked to quit. It should be back in a minute or two.', 'Restart', true))) return;
    await act('Restart', async () => {
      await invoke('power', { action: 'restart' });
      toast('Restarting… MiniLink will tell you when it’s back.', 'success', 6000);
    });
  },
  async shutdown() {
    if (!(await confirm('Shut down the Mac?', 'Heads up: a Mac that’s fully shut down can’t be turned back on over the network. Someone will need to press its power button. Sleep is usually the better choice.', 'Shut down', true))) return;
    await act('Shut down', async () => {
      await invoke('power', { action: 'shutdown' });
      toast('Shutting down', 'success');
    });
  },
};

function powerMenu() {
  const menu = h('div.menu',
    h('button.menu-item', { onclick: () => powerActions.displayOff() }, icon('monitorOff', 16), 'Turn display off'),
    h('button.menu-item', { onclick: () => powerActions.sleep() }, icon('moon', 16), 'Sleep'),
    h('button.menu-item', { onclick: () => powerActions.restart() }, icon('restart', 16), 'Restart…'),
    h('div.menu-sep'),
    h('button.menu-item.danger', { onclick: () => powerActions.shutdown() }, icon('power', 16), 'Shut down…'),
  );
  const wrap = h('div.dropdown',
    h('button.btn', { onclick: (e) => { e.stopPropagation(); wrap.classList.toggle('open'); } }, icon('power', 16), 'Power', icon('chevron', 14)),
    menu,
  );
  document.addEventListener('click', () => wrap.classList.remove('open'));
  return wrap;
}

function metric(key, label, ico) {
  const value = h('div.metric-value', '—');
  const sub = h('div.metric-sub', '');
  const bar = h('div.bar', h('div.bar-fill'));
  const chart = h('div.metric-chart');
  const card = h('div.card.metric', { 'data-metric': key },
    h('div.metric-head', icon(ico, 16), h('span', label)),
    value, sub, bar, chart,
  );
  return { card, value, sub, bar, chart };
}

function checkRow() {
  const ico = h('span.check-ico');
  const title = h('div.check-title');
  const detail = h('div.check-detail');
  const row = h('div.check-row', ico, h('div', title, detail));
  return {
    row,
    set(state, t, d) {
      row.className = 'check-row ' + state;
      ico.replaceChildren(icon(state === 'ok' ? 'check' : state === 'bad' ? 'x' : state === 'warn' ? 'alert' : 'info', 14));
      title.textContent = t;
      detail.textContent = d || '';
    },
  };
}

export function mountOverview(el) {
  r.name = h('h1', 'Mac mini');
  r.sub = h('div.view-sub', '');
  r.pill = h('span.pill', h('span.dot'), h('span.pill-text', 'Checking…'));
  r.screenBtn = h('button.btn.primary', { onclick: () => (location.hash = '#screen') }, icon('screen', 16), 'View screen');
  r.wakeBtn = h('button.btn.primary', { onclick: () => powerActions.wake() }, icon('sun', 16), 'Wake');
  r.banner = h('div.banners');

  r.cpu = metric('cpu', 'CPU', 'cpu');
  r.mem = metric('mem', 'Memory', 'overview');
  r.disk = metric('disk', 'Storage', 'files');
  r.net = metric('net', 'Network', 'wifi');

  r.checks = {
    awake: checkRow(), restart: checkRow(), womp: checkRow(), screen: checkRow(), ssh: checkRow(), login: checkRow(), fv: checkRow(),
  };
  r.fixPower = h('button.btn.sm', { onclick: fixPower }, icon('zap', 14), 'Fix power settings');
  r.fixScreen = h('button.btn.sm', { onclick: enableScreen }, icon('screen', 14), 'Turn on Screen Sharing');
  r.procs = h('tbody');
  r.about = h('dl.about');
  r.offline = h('div.card.offline-card',
    h('div.offline-art', icon('moon', 28)),
    h('div',
      h('h2', 'Your Mac isn’t answering'),
      h('p.muted', 'It may be asleep, restarting, off, or off the network. If it’s asleep, Wake usually brings it back within a few seconds.'),
      h('div.row-gap', h('button.btn.primary', { onclick: () => powerActions.wake() }, icon('sun', 16), 'Wake it up'),
        h('button.btn', { onclick: () => invoke('refresh') }, icon('refresh', 16), 'Check again')),
      r.lastSeen = h('div.small.muted', ''),
    ),
  );

  el.replaceChildren(
    h('header.view-head',
      h('div', r.name, r.sub),
      h('div.head-actions', r.pill, r.wakeBtn, r.screenBtn, (r.power = powerMenu())),
    ),
    r.banner,
    r.offline,
    h('div.metrics', r.cpu.card, r.mem.card, r.disk.card, r.net.card),
    h('div.split',
      h('div.card',
        h('div.card-head', h('h2', 'Always-on health'), h('div.row-gap', r.fixScreen, r.fixPower)),
        h('div.checks', Object.values(r.checks).map((c) => c.row)),
      ),
      h('div.stack',
        h('div.card',
          h('div.card-head', h('h2', 'Busiest processes')),
          h('table.table', h('thead', h('tr', h('th', 'Process'), h('th.num', 'CPU'), h('th.num', 'Memory'))), r.procs),
        ),
        h('div.card', h('div.card-head', h('h2', 'About this Mac')), r.about),
      ),
    ),
  );
  subscribe(update);
}

async function fixPower() {
  await act('Power settings', async () => {
    r.fixPower.disabled = true;
    await invoke('make_always_on');
    toast('Done: the Mac will stay awake, wake for network access and restart after power cuts.', 'success', 6000);
  });
  r.fixPower.disabled = false;
}

async function enableScreen() {
  await act('Screen Sharing', async () => {
    r.fixScreen.disabled = true;
    await invoke('enable_screen_sharing');
    toast('Screen Sharing is on', 'success');
  });
  r.fixScreen.disabled = false;
}

function banner(kind, text, actions = []) {
  return h('div.banner.' + kind, icon(kind === 'error' ? 'alert' : 'info', 18), h('div.banner-text', text), h('div.row-gap', actions));
}

function update(s) {
  const st = s.stats;
  r.name.textContent = macName();
  const bits = [];
  if (st?.model) bits.push(st.chip ? `${st.chip}` : st.model);
  if (st?.os) bits.push(st.os);
  if (s.ip) bits.push(s.ip);
  r.sub.textContent = bits.join('  ·  ') || s.host;

  const online = s.online;
  r.pill.className = 'pill ' + (online ? 'ok' : s.configured ? 'bad' : '');
  r.pill.querySelector('.pill-text').textContent = online
    ? `${st ? `Online · up ${duration(st.uptime_secs)}` : 'Online'}${remoteNote(s)}`
    : 'Offline';
  r.wakeBtn.hidden = online;
  r.screenBtn.hidden = !online;
  r.power.hidden = !online;
  r.offline.hidden = online;
  r.lastSeen.textContent = s.last_seen ? `Last seen ${ago(s.last_seen)}` : '';
  document.querySelector('#view-overview')?.classList.toggle('is-offline', !online);

  // Banners for anything that needs the user.
  const b = [];
  if (online && s.error_kind === 'auth') {
    b.push(banner('error', s.error, [h('button.btn.sm', { onclick: () => (location.hash = '#setup') }, 'Re-enter password')]));
  } else if (online && s.error_kind === 'no_password') {
    b.push(banner('info', s.error, [h('button.btn.sm', { onclick: () => (location.hash = '#setup') }, 'Enter password')]));
  } else if (s.error_kind === 'hostkey') {
    b.push(banner('error', s.error, [h('button.btn.sm', {
      onclick: async () => {
        if (await confirm('Trust the Mac’s new identity?', 'Only do this if you reinstalled or reset the Mac. MiniLink will remember the new key.', 'Trust it')) {
          await invoke('trust_new_host_key');
        }
      },
    }, 'Trust new identity')]));
  } else if (online && s.error_kind === 'ssh_off') {
    b.push(banner('info', s.error));
  } else if (online && s.error && !st) {
    b.push(banner('error', s.error));
  }
  r.banner.replaceChildren(...b);

  // Metrics
  const hist = store.history;
  if (st) {
    const cpu = st.cpu_user + st.cpu_sys;
    r.cpu.value.textContent = `${cpu.toFixed(0)}%`;
    r.cpu.sub.textContent = `${st.cpu_count} cores · load ${st.load[0].toFixed(2)}`;
    setBar(r.cpu.bar, cpu);
    r.cpu.chart.replaceChildren(sparkline(hist.cpu, { max: 100 }));

    const memPct = st.mem_total ? (st.mem_used / st.mem_total) * 100 : 0;
    r.mem.value.textContent = bytes(st.mem_used);
    r.mem.sub.textContent = `of ${bytes(st.mem_total, 0)}${st.swap_used_mb > 1 ? ` · swap ${bytes(st.swap_used_mb * 1048576)}` : ''}`;
    setBar(r.mem.bar, memPct);
    r.mem.chart.replaceChildren(sparkline(hist.mem, { max: 100, color: 'var(--violet)' }));

    const used = st.disk_total - st.disk_free;
    const diskPct = st.disk_total ? (used / st.disk_total) * 100 : 0;
    r.disk.value.textContent = `${bytes(st.disk_free, 0)} free`;
    r.disk.sub.textContent = `${bytes(used, 0)} used of ${bytes(st.disk_total, 0)}`;
    setBar(r.disk.bar, diskPct);
    r.disk.chart.replaceChildren();

    r.net.value.replaceChildren(h('span.net-down', '↓ ', rate(st.net_rx_rate)), h('span.net-up', '↑ ', rate(st.net_tx_rate)));
    r.net.sub.textContent = st.iface ? `${st.iface}${st.iface === 'en0' ? ' (Ethernet)' : ''}` : '';
    r.net.bar.hidden = true;
    const top = Math.max(...hist.rx, ...hist.tx, 1024);
    r.net.chart.replaceChildren(
      h('div.dual', sparkline(hist.rx, { max: top, color: 'var(--accent)' }), sparkline(hist.tx, { max: top, color: 'var(--green)' })),
    );

    r.procs.replaceChildren(...st.top.slice(0, 7).map((p) =>
      h('tr', h('td.proc-name', { title: `PID ${p.pid}` }, p.name), h('td.num', `${p.cpu.toFixed(1)}%`), h('td.num', `${p.mem.toFixed(1)}%`)),
    ));

    const row = (k, v) => [h('dt', k), h('dd', v || '—')];
    r.about.replaceChildren(
      ...row('Name', st.name),
      ...row('Model', st.model),
      ...row('macOS', st.build ? `${st.os} (${st.build})` : st.os),
      ...row('Logged in', st.console_user && st.console_user !== 'root' ? st.console_user : 'Nobody (login screen)'),
      ...row('Up since', st.uptime_secs ? new Date((st.sampled_at - st.uptime_secs) * 1000).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' }) : ''),
      ...row('IP address', st.ip),
      ...row('Hardware address', st.mac),
    );
  } else if (!online) {
    for (const m of [r.cpu, r.mem, r.disk, r.net]) m.sub.textContent = 'Offline';
  } else {
    for (const m of [r.cpu, r.mem, r.disk, r.net]) {
      m.value.textContent = '—';
      m.sub.textContent = s.ssh_port_open ? 'Connecting…' : 'Needs Remote Login';
    }
  }

  // Always-on checklist
  const c = r.checks;
  const known = !!st;
  const unknown = (t) => ['info', t, online ? 'Needs Remote Login to check' : 'Unknown while offline'];
  c.awake.set(...(known
    ? st.pm_sleep === 0 ? ['ok', 'Never sleeps on its own', 'System sleep is off'] : ['bad', 'Goes to sleep when idle', `System sleep after ${st.pm_sleep} min. Fix power settings turns this off.`]
    : unknown('Never sleeps on its own')));
  c.restart.set(...(known
    ? st.pm_autorestart ? ['ok', 'Restarts after a power cut', 'Comes back on its own when power returns'] : ['bad', 'Stays off after a power cut', 'Fix power settings turns on automatic restart']
    : unknown('Restarts after a power cut')));
  c.womp.set(...(known
    ? st.pm_womp ? ['ok', 'Wakes for network access', 'The Wake button and tray menu will work'] : ['warn', 'Won’t wake from the network', 'Fix power settings turns on Wake for network access']
    : unknown('Wakes for network access')));
  c.screen.set(...(s.vnc_port_open ? ['ok', 'Screen Sharing is on', 'Port 5900 is answering'] : online ? ['bad', 'Screen Sharing is off', 'Turn it on in System Settings → General → Sharing, or use the button above'] : ['info', 'Screen Sharing', 'Unknown while offline']));
  c.ssh.set(...(s.ssh_port_open ? ['ok', 'Remote Login is on', s.ssh_connected ? 'Connected over SSH' : 'Port 22 is answering'] : online ? ['bad', 'Remote Login is off', 'Turn it on in System Settings → General → Sharing'] : ['info', 'Remote Login', 'Unknown while offline']));
  c.login.set(...(known
    ? st.autologin_user ? ['ok', `Logs in automatically as ${st.autologin_user}`, 'Apps you leave running come back after a restart'] : ['info', 'Waits at the login screen after a restart', 'You can log in through Screen Sharing. To skip it: Users & Groups → Automatically log in as.']
    : unknown('Automatic login')));
  c.fv.set(...(known
    ? st.filevault_on ? ['warn', 'FileVault is on', 'After a power cut, the Mac may wait for its password before it reconnects'] : ['ok', 'FileVault is off', 'Nothing blocks the Mac from coming back after a restart']
    : unknown('Disk encryption')));
  r.fixPower.hidden = !(known && (st.pm_sleep !== 0 || !st.pm_autorestart || !st.pm_womp));
  r.fixScreen.hidden = !(online && s.ssh_connected && !s.vnc_port_open);
}

function setBar(bar, pct) {
  bar.hidden = false;
  const fill = bar.firstChild;
  fill.style.width = `${Math.max(0, Math.min(100, pct)).toFixed(1)}%`;
  fill.className = 'bar-fill' + (pct > 90 ? ' hot' : pct > 75 ? ' warm' : '');
}
