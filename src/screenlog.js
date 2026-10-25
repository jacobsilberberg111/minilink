// A rolling log of what happens while connecting to the Mac's screen, so a black or flickering
// picture can be diagnosed from one copy-paste.

const MAX_LINES = 1000;
const lines = [];
const listeners = new Set();

function stamp() {
  return new Date().toTimeString().slice(0, 8) + '.' + String(Date.now() % 1000).padStart(3, '0');
}

export function slog(msg) {
  const line = `${stamp()}  ${msg}`;
  lines.push(line);
  if (lines.length > MAX_LINES) lines.shift();
  for (const fn of listeners) fn(line);
}

export function logLines() {
  return lines.slice();
}

export function clearLog() {
  lines.length = 0;
  for (const fn of listeners) fn(null);
}

/** Calls fn with each new line, or with null when the log is cleared. */
export function onLog(fn) {
  listeners.add(fn);
  return () => listeners.delete(fn);
}
