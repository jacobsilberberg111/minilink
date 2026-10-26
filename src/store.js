import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export { invoke, listen };

const HISTORY = 60;

export const store = {
  status: null,
  settings: null,
  history: { cpu: [], mem: [], rx: [], tx: [] },
  lastSample: 0,
  subs: new Set(),
};

export function subscribe(fn) {
  store.subs.add(fn);
  if (store.status) fn(store.status);
  return () => store.subs.delete(fn);
}

function push(arr, v) {
  arr.push(v);
  if (arr.length > HISTORY) arr.shift();
}

export function setStatus(s) {
  store.status = s;
  const st = s.stats;
  if (st && st.sampled_at && st.sampled_at !== store.lastSample) {
    store.lastSample = st.sampled_at;
    push(store.history.cpu, st.cpu_user + st.cpu_sys);
    push(store.history.mem, st.mem_total ? (st.mem_used / st.mem_total) * 100 : 0);
    push(store.history.rx, st.net_rx_rate);
    push(store.history.tx, st.net_tx_rate);
  }
  for (const fn of store.subs) {
    try { fn(s); } catch (e) { console.error(e); }
  }
}

export async function loadSettings() {
  store.settings = await invoke('get_settings');
  return store.settings;
}

/** Friendly display name for the Mac. */
export function macName() {
  const s = store.status;
  return s?.stats?.name || s?.display_name || store.settings?.host?.replace(/\.local$/, '') || 'Mac mini';
}

/**
 * " · remote, 23 ms" when the Mac is reached through remote access, else "". `short` leaves out
 * the details, for the sidebar.
 */
export function remoteNote(s, short = false) {
  if (s?.via !== 'direct' && s?.via !== 'relay') return '';
  if (short) return s.via === 'relay' ? ' · remote (relay)' : ' · remote';
  return ` · remote, ${s.via === 'relay' ? 'relayed, ' : ''}${s.rtt_ms} ms`;
}
