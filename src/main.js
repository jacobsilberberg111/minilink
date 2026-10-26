import '@xterm/xterm/css/xterm.css';
import './styles.css';
import { $, $$, h, icon, duration, ago } from './ui.js';
import { invoke, listen, loadSettings, setStatus, subscribe, macName, store, remoteNote } from './store.js';
import { mountSetup, showSetup } from './setup.js';
import { mountOverview, powerActions } from './overview.js';
import { mountScreen, showScreen, hideScreen } from './screen.js';
import { mountTerminal, showTerminal, hideTerminal } from './terminal.js';
import { mountFiles, showFiles, hideFiles } from './files.js';
import { mountSettings, showSettings } from './settings.js';

const views = {
  setup: { show: showSetup },
  overview: {},
  screen: { show: showScreen, hide: hideScreen },
  terminal: { show: showTerminal, hide: hideTerminal },
  files: { show: showFiles, hide: hideFiles },
  settings: { show: showSettings },
};
let current = null;

function route() {
  let name = location.hash.slice(1) || 'overview';
  if (!views[name]) name = 'overview';
  if (!store.status?.configured && !store.settings?.host && name !== 'setup') name = 'setup';
  if (name === current) return;
  if (current) views[current].hide?.();
  current = name;
  for (const v of $$('.view')) v.classList.toggle('active', v.id === `view-${name}`);
  for (const b of $$('.nav-item')) b.classList.toggle('active', b.dataset.view === name);
  document.body.dataset.view = name;
  views[name].show?.();
}

function sidebar() {
  const nav = [
    ['overview', 'Overview', 'overview'],
    ['screen', 'Screen', 'screen'],
    ['terminal', 'Terminal', 'terminal'],
    ['files', 'Files', 'files'],
    ['settings', 'Settings', 'settings'],
  ];
  return h('aside.sidebar',
    h('div.brand', h('img', { src: 'icon.png', alt: '' }), h('span', 'MiniLink')),
    h('div.device-card#device-card',
      h('div.device-card-name#dev-name', 'Mac mini'),
      h('div.device-card-state', h('span.dot#dev-dot'), h('span#dev-state', 'Checking…')),
    ),
    h('nav.nav', nav.map(([id, label, ico]) =>
      h('button.nav-item', { 'data-view': id, onclick: () => (location.hash = '#' + id) }, icon(ico, 18), h('span', label)),
    )),
    h('div.sidebar-foot#sidebar-foot'),
  );
}

function updateSidebar(s) {
  $('#dev-name').textContent = s.configured ? macName() : 'No Mac yet';
  const dot = $('#dev-dot');
  dot.className = 'dot ' + (!s.configured ? '' : s.online ? 'ok' : 'bad');
  $('#dev-state').textContent = !s.configured
    ? 'Not set up'
    : s.online
      ? (remoteNote(s) ? `Online${remoteNote(s, true)}` : s.stats ? `Online · up ${duration(s.stats.uptime_secs)}` : 'Online')
      : `Offline${s.last_seen ? ` · seen ${ago(s.last_seen)}` : ''}`;
  const foot = $('#sidebar-foot');
  if (s.configured && !s.online) {
    if (!foot.querySelector('.wake')) foot.replaceChildren(h('button.btn.primary.wide.wake', { onclick: () => powerActions.wake() }, icon('sun', 16), 'Wake Mac'));
  } else if (s.configured && s.stats) {
    const cpu = (s.stats.cpu_user + s.stats.cpu_sys).toFixed(0);
    const mem = s.stats.mem_total ? Math.round((s.stats.mem_used / s.stats.mem_total) * 100) : 0;
    foot.replaceChildren(h('div.mini-stats',
      h('div', h('span.muted', 'CPU'), h('b', `${cpu}%`)),
      h('div', h('span.muted', 'RAM'), h('b', `${mem}%`)),
    ));
  } else {
    foot.replaceChildren();
  }
}

async function boot() {
  document.body.append(
    h('div.app',
      sidebar(),
      h('main.main',
        h('section.view#view-setup'),
        h('section.view#view-overview'),
        h('section.view.flush#view-screen'),
        h('section.view.flush#view-terminal'),
        h('section.view#view-files'),
        h('section.view#view-settings'),
      ),
    ),
    h('div#toast-host'),
    h('dialog#modal'),
  );

  await loadSettings();
  mountSetup($('#view-setup'));
  mountOverview($('#view-overview'));
  mountScreen($('#view-screen'));
  mountTerminal($('#view-terminal'));
  mountFiles($('#view-files'));
  mountSettings($('#view-settings'));

  subscribe(updateSidebar);
  await listen('status', (e) => setStatus(e.payload));
  await listen('navigate', (e) => (location.hash = '#' + e.payload));
  setStatus(await invoke('get_status'));
  invoke('refresh');

  window.addEventListener('hashchange', route);
  route();
  // Re-route once the first real status arrives (e.g. send a fresh install to setup).
  let routed = false;
  subscribe((s) => {
    if (routed || !s.checked_at) return;
    routed = true;
    if (!s.configured) location.hash = '#setup';
    route();
  });
}

boot();
