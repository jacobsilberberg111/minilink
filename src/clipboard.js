// Moves text between this computer's clipboard and the Mac's (pbcopy / pbpaste over SSH).

import { readText, writeText } from '@tauri-apps/plugin-clipboard-manager';
import { here, onMac, toast } from './ui.js';
import { invoke } from './store.js';

export { readText, writeText };

/** Puts the PC clipboard on the Mac's clipboard. Resolves with the text sent, or null. */
export async function pcToMac() {
  let text = '';
  try { text = await readText(); } catch { /* nothing usable on the clipboard */ }
  if (!text) {
    toast(`The ${onMac ? 'clipboard here' : 'PC clipboard'} is empty, or holds something that isn’t text`, 'info');
    return null;
  }
  try {
    await invoke('clipboard_to_mac', { text });
    toast('PC clipboard copied to the Mac. Paste it there with ⌘V or pbpaste.', 'success');
    return text;
  } catch (e) {
    toast(`Couldn’t reach the Mac’s clipboard: ${e}`, 'error');
    return null;
  }
}

/** Puts the Mac's clipboard on the PC clipboard. Resolves with the text received, or null. */
export async function macToPc() {
  try {
    const text = await invoke('clipboard_from_mac');
    if (!text) {
      toast('The Mac’s clipboard is empty', 'info');
      return null;
    }
    await writeText(text);
    toast(`Mac clipboard copied to ${here}. Paste it with ${onMac ? '⌘V' : 'Ctrl+V'}.`, 'success');
    return text;
  } catch (e) {
    toast(`Couldn’t read the Mac’s clipboard: ${e}`, 'error');
    return null;
  }
}
