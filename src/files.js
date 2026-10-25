import { open as openDialog, save as saveDialog } from '@tauri-apps/plugin-dialog';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { h, icon, bytes, dateTime, toast, modal, confirm } from './ui.js';
import { invoke, listen, store, subscribe } from './store.js';

let r = {};
let cwd = null;
let home = null;
let entries = [];
let selected = null;
let showHidden = false;
let loading = false;
let visible = false;
const transfers = new Map();

function join(dir, name) {
  return dir.endsWith('/') ? dir + name : `${dir}/${name}`;
}

function parent(path) {
  if (!path || path === '/') return '/';
  const p = path.replace(/\/+$/, '');
  const i = p.lastIndexOf('/');
  return i <= 0 ? '/' : p.slice(0, i);
}

async function load(path) {
  if (loading) return;
  if (!store.status?.ssh_connected) {
    showEmpty('Files need Remote Login', store.status?.online
      ? 'Turn on Remote Login in the Mac’s Sharing settings.'
      : 'The Mac is offline right now.');
    return;
  }
  loading = true;
  r.list.classList.add('loading');
  try {
    const res = await invoke('fs_list', { path: path ?? cwd ?? null });
    if (home == null) home = res.path;
    cwd = res.path;
    entries = res.entries;
    selected = null;
    render();
  } catch (e) {
    toast(String(e), 'error', 7000);
    if (cwd == null) showEmpty('Couldn’t open that folder', String(e));
  } finally {
    loading = false;
    r.list.classList.remove('loading');
  }
}

function showEmpty(title, body) {
  r.list.replaceChildren(h('div.empty', h('div.overlay-ico', icon('files', 26)), h('h2', title), h('p.muted', body)));
  r.crumbs.replaceChildren();
}

function crumbs() {
  const parts = cwd.split('/').filter(Boolean);
  const nodes = [h('button.crumb', { onclick: () => load('/') }, 'Macintosh HD')];
  let acc = '';
  for (const p of parts) {
    acc += '/' + p;
    const target = acc;
    nodes.push(h('span.crumb-sep', '›'), h('button.crumb', { onclick: () => load(target) }, p));
  }
  r.crumbs.replaceChildren(...nodes);
  r.crumbs.scrollLeft = r.crumbs.scrollWidth;
}

function kindOf(e) {
  if (e.is_dir) return e.name.endsWith('.app') ? 'Application' : 'Folder';
  const ext = e.name.includes('.') ? e.name.split('.').pop().toUpperCase() : '';
  return ext ? `${ext} file` : 'File';
}

function render() {
  crumbs();
  const list = entries.filter((e) => showHidden || !e.name.startsWith('.'));
  r.count.textContent = `${list.length} item${list.length === 1 ? '' : 's'}`;
  if (!list.length) {
    r.list.replaceChildren(h('div.empty-small.center', 'This folder is empty. Drop files here to upload them.'));
    return;
  }
  r.list.replaceChildren(h('table.table.files-table',
    h('thead', h('tr', h('th', 'Name'), h('th', 'Kind'), h('th.num', 'Size'), h('th.num', 'Modified'), h('th.actions', ''))),
    h('tbody', list.map((e) => {
      const tr = h('tr', {
        class: e.is_dir ? 'is-dir' : '',
        tabindex: 0,
        onclick: () => select(tr, e),
        ondblclick: () => activate(e),
        onkeydown: (ev) => { if (ev.key === 'Enter') activate(e); if (ev.key === 'Delete') trash(e); },
        oncontextmenu: (ev) => { ev.preventDefault(); select(tr, e); },
      },
        h('td', h('div.fname', icon(e.is_dir ? 'folder' : 'file', 16), h('span', e.name), e.is_link ? h('span.badge', 'alias') : null)),
        h('td.muted', kindOf(e)),
        h('td.num.muted', e.is_dir ? '—' : bytes(e.size)),
        h('td.num.muted', dateTime(e.modified)),
        h('td.actions',
          e.is_dir ? null : h('button.icon-btn', { title: 'Download', onclick: (ev) => { ev.stopPropagation(); download(e); } }, icon('download', 15)),
          h('button.icon-btn', { title: 'Rename', onclick: (ev) => { ev.stopPropagation(); rename(e); } }, icon('edit', 15)),
          h('button.icon-btn', { title: 'Move to Trash', onclick: (ev) => { ev.stopPropagation(); trash(e); } }, icon('trash', 15)),
        ),
      );
      return tr;
    })),
  ));
}

function select(tr, e) {
  for (const row of r.list.querySelectorAll('tr.sel')) row.classList.remove('sel');
  tr.classList.add('sel');
  selected = e;
}

function activate(e) {
  if (e.is_dir) load(e.path);
  else download(e);
}

/** Registers a transfer; small files can finish before invoke() returns, so keep any progress already seen. */
function track(id, info) {
  const seen = transfers.get(id);
  const t = { done: 0, total: 0, ...info, ...(seen ? { done: seen.done, total: seen.total || info.total, finished: seen.finished, error: seen.error } : {}) };
  transfers.set(id, t);
  renderTransfers();
  if (t.finished && !t.error && t.dir === 'up' && t.target === cwd) load(cwd);
}

async function download(e) {
  const local = await saveDialog({ defaultPath: e.name, title: 'Save from Mac' });
  if (!local) return;
  try {
    const id = await invoke('fs_download', { remote: e.path, local });
    track(id, { name: e.name, dir: 'down', total: e.size });
  } catch (err) {
    toast(String(err), 'error');
  }
}

async function upload(paths) {
  if (!cwd) return;
  for (const local of paths) {
    try {
      const id = await invoke('fs_upload', { local, remoteDir: cwd });
      track(id, { name: local.split(/[\\/]/).pop(), dir: 'up', target: cwd });
    } catch (err) {
      toast(String(err), 'error');
    }
  }
}

async function pickUpload() {
  const picked = await openDialog({ multiple: true, title: 'Upload to Mac' });
  if (!picked) return;
  upload(Array.isArray(picked) ? picked : [picked]);
}

async function newFolder() {
  const name = await modal({
    title: 'New folder', input: { placeholder: 'Folder name', value: 'untitled folder' },
    buttons: [{ label: 'Cancel', value: null }, { label: 'Create', value: true, primary: true }],
  });
  if (!name) return;
  try {
    await invoke('fs_mkdir', { path: join(cwd, name) });
    load(cwd);
  } catch (e) {
    toast(String(e), 'error');
  }
}

async function rename(e) {
  const name = await modal({
    title: `Rename “${e.name}”`, input: { value: e.name },
    buttons: [{ label: 'Cancel', value: null }, { label: 'Rename', value: true, primary: true }],
  });
  if (!name || name === e.name) return;
  try {
    await invoke('fs_rename', { from: e.path, to: join(parent(e.path), name) });
    load(cwd);
  } catch (err) {
    toast(String(err), 'error');
  }
}

async function trash(e) {
  if (!(await confirm(`Move “${e.name}” to the Trash?`, 'You can get it back from the Trash on the Mac.', 'Move to Trash', true))) return;
  try {
    await invoke('fs_trash', { path: e.path });
    toast(`Moved “${e.name}” to the Trash`, 'success');
    load(cwd);
  } catch (err) {
    toast(String(err), 'error', 7000);
  }
}

function renderTransfers() {
  const items = [...transfers.entries()];
  r.transfers.hidden = items.length === 0;
  r.transfers.replaceChildren(...items.map(([id, t]) => {
    const pct = t.total ? Math.round((t.done / t.total) * 100) : t.finished ? 100 : 0;
    return h('div.transfer' + (t.error ? '.failed' : t.finished ? '.done' : ''),
      icon(t.dir === 'up' ? 'upload' : 'download', 15),
      h('div.transfer-main',
        h('div.transfer-name', t.name),
        h('div.bar.thin', h('div.bar-fill', { style: { width: `${pct}%` } })),
        h('div.transfer-sub', t.error ? t.error : t.finished ? `Done · ${bytes(t.total)}` : `${bytes(t.done)}${t.total ? ` of ${bytes(t.total)}` : ''}`),
      ),
      t.finished ? h('button.icon-btn', { title: 'Dismiss', onclick: () => { transfers.delete(id); renderTransfers(); } }, icon('x', 14)) : null,
    );
  }));
}

export function mountFiles(el) {
  r.crumbs = h('div.crumbs');
  r.list = h('div.file-list');
  r.count = h('span.small.muted');
  r.transfers = h('div.transfers', { hidden: true });
  r.drop = h('div.drop-hint', icon('upload', 28), h('div', 'Drop to upload to this folder'));
  const hiddenToggle = h('input', { type: 'checkbox' });
  hiddenToggle.addEventListener('change', () => { showHidden = hiddenToggle.checked; render(); });
  const place = (label, path) => h('button.chip-btn', { onclick: () => load(path()) }, label);

  el.replaceChildren(
    h('header.view-head.compact',
      h('div', h('h1', 'Files')),
      h('div.toolbar',
        h('button.btn.sm.icon-only', { title: 'Up one folder', onclick: () => cwd && load(parent(cwd)) }, icon('up', 14)),
        h('button.btn.sm.icon-only', { title: 'Refresh', onclick: () => load(cwd) }, icon('refresh', 14)),
        h('button.btn.sm', { onclick: newFolder }, icon('plus', 14), 'New folder'),
        h('button.btn.sm.primary', { onclick: pickUpload }, icon('upload', 14), 'Upload'),
      ),
    ),
    h('div.places',
      place('Home', () => home),
      place('Desktop', () => home && join(home, 'Desktop')),
      place('Documents', () => home && join(home, 'Documents')),
      place('Downloads', () => home && join(home, 'Downloads')),
      place('Applications', () => '/Applications'),
      h('div.spacer'),
      h('label.tog', hiddenToggle, h('span.tog-track'), h('span', 'Hidden files')),
      r.count,
    ),
    r.crumbs,
    h('div.file-stage', r.list, r.drop),
    r.transfers,
  );

  listen('transfer', (e) => {
    const p = e.payload;
    const t = transfers.get(p.id) || { name: p.name };
    Object.assign(t, { done: p.done, total: p.total || t.total, finished: p.finished, error: p.error });
    transfers.set(p.id, t);
    renderTransfers();
    if (p.finished) {
      if (p.error) toast(`${t.name}: ${p.error}`, 'error', 7000);
      else if (t.dir === 'up' && t.target === cwd) load(cwd);
    }
  });

  getCurrentWebview().onDragDropEvent((e) => {
    if (!visible) return;
    const type = e.payload.type;
    if (type === 'enter' || type === 'over') r.drop.classList.add('show');
    else r.drop.classList.remove('show');
    if (type === 'drop' && e.payload.paths?.length) upload(e.payload.paths);
  });

  subscribe((s) => {
    if (visible && cwd == null && s.ssh_connected && !loading) load(null);
  });
}

export function showFiles() {
  visible = true;
  if (cwd == null) load(null);
}

export function hideFiles() {
  visible = false;
}
