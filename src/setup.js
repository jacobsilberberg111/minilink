import { h, icon, toast } from './ui.js';
import { invoke, loadSettings, store } from './store.js';

let root;
let els = {};
let pickedIp = null;
let scanning = false;
// 'find': the Mac is on this network; 'invite': join from anywhere with an invite made on the Mac.
let mode = 'find';
const isMac = navigator.userAgent.includes('Mac');

function guide() {
  const step = (n, title, body) => h('li.step', h('span.step-n', n), h('div', h('div.step-title', title), h('div.step-body', body)));
  return h('div.card.guide',
    h('h2', 'First time? Set up the Mac once'),
    h('p.muted.small', 'A brand-new Mac won’t show up here until it’s been through Apple’s setup. For these 15 minutes, plug it into any TV or monitor with HDMI and connect a keyboard and mouse.'),
    h('ol.steps',
      step(1, 'Finish Apple’s setup', h('span', 'Join your network (an Ethernet cable is best for an always-on Mac) and create your account. ', h('b', 'Write down the account name and password.'), ' If asked about FileVault, leaving it off lets the Mac come back on its own after a power cut.')),
      step(2, 'Open System Settings → General → Sharing', 'Turn on Screen Sharing so you can see and control the desktop from here.'),
      step(3, 'Turn on Remote Login', h('span', 'Then click ', h('b', 'ⓘ'), ' next to it and switch on ', h('b', 'Allow full disk access for remote users'), '. This powers live stats, the terminal and file transfer.')),
      step(4, 'Unplug the screen and press Scan', 'Once connected, MiniLink can switch off sleep and turn on restart-after-power-failure for you.'),
    ),
    h('div.tip', icon('zap', 16), h('div',
      h('b', 'No monitor? '),
      'A cheap HDMI “dummy plug” makes macOS think a screen is attached, which gives sharper, smoother screen sharing.')),
  );
}

// Apple Silicon Mac minis report generic "MacNN,N" model IDs, so list them explicitly.
const MINI_MODELS = ['Mac14,3', 'Mac14,12', 'Mac16,10', 'Mac16,11'];
function isMini(d) {
  return /^Macmini/.test(d.model || '') || MINI_MODELS.includes(d.model) || /mini/i.test(`${d.name} ${d.host}`);
}

function deviceRow(d) {
  const chip = (on, label) => h('span.chip' + (on ? '.on' : ''), on ? icon('check', 12) : null, label);
  const row = h('button.device-row', {
    type: 'button',
    onclick: () => {
      els.host.value = d.host;
      pickedIp = d.ip || null;
      for (const r of els.list.querySelectorAll('.device-row')) r.classList.remove('picked');
      row.classList.add('picked');
      (els.user.value ? els.pass : els.user).focus();
    },
  },
    h('div.device-ico', icon('screen', 20)),
    h('div.device-meta',
      h('div.device-title', d.name),
      h('div.device-sub', [d.host, d.ip].filter(Boolean).join(' · ')),
    ),
    h('div.device-chips', chip(d.screen_sharing, 'Screen'), chip(d.ssh, 'SSH')),
  );
  return row;
}

async function scan() {
  if (scanning) return;
  scanning = true;
  els.scan.disabled = true;
  els.list.replaceChildren(h('div.scanning', h('span.spinner'), 'Looking for Macs on your network…'));
  try {
    const devices = await invoke('discover');
    if (!devices.length) {
      els.list.replaceChildren(h('div.empty-small',
        'No Macs found. A brand-new Mac only appears after Apple’s setup is done (see the steps on the right). Otherwise make sure it’s on and on the same network, or type its address below.'));
    } else {
      els.list.replaceChildren(...devices.map(deviceRow));
      // Pre-fill only when exactly one Mac mini answered, so we never guess the wrong Mac.
      const minis = devices.filter(isMini);
      if (!els.host.value && minis.length === 1) els.list.children[devices.indexOf(minis[0])].click();
    }
  } catch (e) {
    els.list.replaceChildren(h('div.empty-small', `Scan failed: ${e}`));
  } finally {
    scanning = false;
    els.scan.disabled = false;
  }
}

function setMode(m) {
  mode = m;
  const invite = m === 'invite';
  els.findPart.hidden = invite;
  els.invitePart.hidden = !invite;
  els.head.textContent = invite ? 'Join with an invite' : 'Find your Mac';
  els.scan.hidden = invite;
  els.modeLink.replaceChildren(invite ? '← The Mac is on this network' : 'Away from the Mac? Join with an invite →');
  els.error.textContent = '';
  setTimeout(() => (invite ? els.invite : els.host).focus(), 30);
}

async function submit(e) {
  e.preventDefault();
  els.error.textContent = '';
  els.go.disabled = true;
  els.go.replaceChildren(h('span.spinner.sm'), mode === 'invite' ? 'Pairing with your Mac…' : 'Connecting…');
  try {
    const res = mode === 'invite'
      ? await invoke('remote_join', {
        invite: els.invite.value,
        username: els.user.value,
        password: els.pass.value,
        remember: els.remember.checked,
      })
      : await invoke('connect', {
        host: els.host.value,
        username: els.user.value,
        password: els.pass.value,
        remember: els.remember.checked,
        ip: pickedIp,
      });
    await loadSettings();
    if (res.ok) {
      toast('Connected to your Mac', 'success');
      els.pass.value = '';
      location.hash = '#overview';
    } else if (res.kind === 'network') {
      els.error.replaceChildren(
        h('div', res.message),
        h('div.small.muted', 'If Remote Login is off you can still use Screen Sharing. '),
        h('button.link', { type: 'button', onclick: () => (location.hash = '#overview') }, 'Continue anyway →'),
      );
    } else {
      els.error.textContent = res.message;
    }
  } catch (err) {
    els.error.textContent = String(err);
  } finally {
    els.go.disabled = false;
    els.go.replaceChildren('Connect');
  }
}

export function mountSetup(el) {
  root = el;
  const s = store.settings || {};
  els.host = h('input.input', { id: 'f-host', placeholder: 'Mac-mini.local or 192.168.1.20', spellcheck: 'false', value: s.host || '', autocomplete: 'off' });
  els.user = h('input.input', { id: 'f-user', placeholder: 'e.g. jacob', spellcheck: 'false', value: s.username || '', autocomplete: 'off' });
  els.pass = h('input.input', { id: 'f-pass', type: 'password', placeholder: 'Your Mac login password' });
  els.remember = h('input', { type: 'checkbox', checked: s.remember_password !== false });
  els.error = h('div.form-error');
  els.go = h('button.btn.primary.wide', { type: 'submit' }, 'Connect');
  els.scan = h('button.btn.ghost.sm', { type: 'button', onclick: scan }, icon('refresh', 14), 'Scan');
  els.list = h('div.device-list');
  els.invite = h('textarea.input.mono.invite-input', { id: 'f-invite', rows: 3, spellcheck: 'false', placeholder: 'minilink-…' });
  els.head = h('h2', 'Find your Mac');
  els.modeLink = h('button.link.mode-link', { type: 'button', onclick: () => setMode(mode === 'invite' ? 'find' : 'invite') });
  els.findPart = h('div',
    els.list,
    h('div.field', h('label', { for: 'f-host' }, 'Address'), els.host),
  );
  els.invitePart = h('div', { hidden: true },
    h('p.small.muted', 'On a device that’s already connected to the Mac, open Settings → Remote access → Invite a device, and paste the invite here. It works from any network.'),
    h('div.field', h('label', { for: 'f-invite' }, 'Invite'), els.invite),
  );

  root.replaceChildren(h('div.setup',
    h('div.setup-hero',
      h('img.hero-icon', { src: 'icon.png', alt: '' }),
      h('div',
        h('h1', 'Connect to your Mac mini'),
        h('p.muted', `MiniLink keeps an eye on your Mac and lets you use its screen, terminal and files from this ${isMac ? 'computer' : 'PC'}.`),
      ),
    ),
    h('div.setup-grid',
      h('form.card.connect', { onsubmit: submit },
        h('div.card-head', els.head, els.scan),
        els.findPart,
        els.invitePart,
        h('div.field-row',
          h('div.field', h('label', { for: 'f-user' }, 'Mac username'), els.user,
            h('div.hint', 'The short account name — same as your home folder’s name.')),
          h('div.field', h('label', { for: 'f-pass' }, 'Password'), els.pass),
        ),
        h('label.check', els.remember, h('span', 'Remember password ', h('span.muted', isMac ? '(saved in your Keychain)' : '(saved in Windows Credential Manager)'))),
        els.error,
        els.go,
        els.modeLink,
      ),
      guide(),
    ),
  ));
}

export function showSetup() {
  setMode(mode);
  if (mode === 'find' && !els.list?.childElementCount) scan();
  const s = store.settings || {};
  if (s.host && !els.host.value) els.host.value = s.host;
  if (s.username && !els.user.value) els.user.value = s.username;
  if (mode === 'find') setTimeout(() => (els.host.value ? (els.user.value ? els.pass : els.user) : els.host).focus(), 50);
}
