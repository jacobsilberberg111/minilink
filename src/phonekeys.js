// The on-screen keyboard for the Screen tab on a phone: opens the phone's own keyboard (through a
// hidden text box) plus a row of keys it doesn't have: Esc, Tab, arrows, and sticky ⌘ ⌥ ⌃ ⇧ that
// apply to the next key. Keys go to whichever viewer is showing the Mac (Turbo or Screen Sharing).

import { h, icon, toast } from './ui.js';

const MODS = [
  ['MetaLeft', '⌘'],
  ['AltLeft', '⌥'],
  ['ControlLeft', '⌃'],
  ['ShiftLeft', '⇧'],
];
const KEYS = [
  ['Escape', 'esc'],
  ['Tab', 'tab'],
  ['ArrowLeft', '←'],
  ['ArrowUp', '↑'],
  ['ArrowDown', '↓'],
  ['ArrowRight', '→'],
  ['Backspace', '⌫'],
  ['Enter', '⏎'],
];

/**
 * `target()` returns the active viewer's `{ pressKey(code, mods), typeText(text, mods) }`, or null
 * when nothing is connected. Returns the keyboard bar and the toolbar button that toggles it.
 */
export function phoneKeyboard(target) {
  const held = new Set();
  const modButtons = new Map();
  const input = h('textarea.kbd-input', {
    autocapitalize: 'off', autocomplete: 'off', autocorrect: 'off', spellcheck: 'false', 'aria-label': 'Type on the Mac',
  });
  // Something to delete, so the phone always reports Backspace.
  const reset = () => { input.value = ' '; };
  reset();

  const release = () => {
    held.clear();
    for (const b of modButtons.values()) b.classList.remove('active');
  };
  const withTarget = (fn) => {
    const t = target();
    if (!t) {
      toast('Connect to the screen first', 'info');
      return;
    }
    fn(t, [...held]);
    release();
  };
  const press = (code) => withTarget((t, mods) => t.pressKey(code, mods));
  const type = (text) => withTarget((t, mods) => {
    const skipped = t.typeText(text, mods);
    if (skipped?.length) toast(`Can’t type ${[...new Set(skipped)].join(' ')} on the Mac from here`, 'info');
  });

  input.addEventListener('beforeinput', (e) => {
    e.preventDefault();
    switch (e.inputType) {
      case 'insertText':
      case 'insertReplacementText':
      case 'insertFromPaste':
        if (e.data) type(e.data);
        else if (e.dataTransfer) type(e.dataTransfer.getData('text/plain'));
        break;
      case 'insertLineBreak':
      case 'insertParagraph':
        press('Enter');
        break;
      case 'deleteContentBackward':
      case 'deleteWordBackward':
        press('Backspace');
        break;
      case 'deleteContentForward':
        press('Delete');
        break;
      default:
        break;
    }
    reset();
  });
  // A hardware keyboard (on an iPad, say) sends these as key presses rather than text.
  input.addEventListener('keydown', (e) => {
    const special = KEYS.some(([code]) => code === e.code) && e.code !== 'Backspace' && e.code !== 'Enter';
    if (special || e.metaKey || e.ctrlKey || e.altKey) {
      e.preventDefault();
      for (const [code] of MODS) {
        const on = { MetaLeft: e.metaKey, AltLeft: e.altKey, ControlLeft: e.ctrlKey, ShiftLeft: e.shiftKey }[code];
        if (on) held.add(code);
      }
      press(e.code);
    }
  });

  const keyButton = (label, onTap) => {
    const b = h('button.kbd-key', { type: 'button' }, label);
    // Keep the phone's keyboard open: don't let the button take focus.
    b.addEventListener('pointerdown', (e) => e.preventDefault());
    b.addEventListener('click', onTap);
    return b;
  };
  for (const [code, label] of MODS) {
    const b = keyButton(label, () => {
      if (held.has(code)) held.delete(code);
      else held.add(code);
      b.classList.toggle('active', held.has(code));
    });
    modButtons.set(code, b);
  }

  const bar = h('div.phone-kbd', { hidden: true },
    input,
    ...modButtons.values(),
    ...KEYS.map(([code, label]) => keyButton(label, () => press(code))),
    keyButton('Done', () => hide()),
  );

  // Sit just above the phone's keyboard while it's open.
  const place = () => {
    const vv = window.visualViewport;
    if (!vv) return;
    const covered = Math.max(0, window.innerHeight - vv.height - vv.offsetTop);
    bar.style.bottom = `${covered}px`;
  };
  window.visualViewport?.addEventListener('resize', place);
  window.visualViewport?.addEventListener('scroll', place);

  const show = () => {
    bar.hidden = false;
    button.classList.add('active');
    input.focus({ preventScroll: true });
    place();
  };
  const hide = () => {
    bar.hidden = true;
    button.classList.remove('active');
    input.blur();
    release();
  };
  const button = h('button.btn.sm.phone-only', { type: 'button', onclick: () => (bar.hidden ? show() : hide()) },
    icon('keyboard', 14), 'Keyboard');
  return { bar, button };
}
