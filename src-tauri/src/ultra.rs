//! Turbo Ultra's keyboard on Windows. A hotkey (Ctrl+Alt+Enter, or the first fallback no other app
//! has taken) turns Ultra on and off from anywhere, and while Ultra is on and MiniLink is in front,
//! a low-level keyboard hook takes every
//! key before Windows does and hands it to the Turbo viewer for the Mac. That's what lets the
//! Windows key, Alt+Tab, Alt+F4 and the rest reach the Mac instead of acting on the PC. The hook
//! only runs while Ultra is on; Ctrl+Alt+Delete and Windows+L still belong to Windows.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{mpsc, OnceLock};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, PostThreadMessageW, SetWindowsHookExW, HHOOK,
    UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, MSG, WH_KEYBOARD_LL, WM_APP, WM_HOTKEY, WM_KEYDOWN,
    WM_SYSKEYDOWN,
};

pub enum Event {
    /// The hotkey: turn Ultra on, or off if it's on.
    Toggle,
    /// A key for the Mac, named like the browser's KeyboardEvent.code.
    Key { code: &'static str, down: bool, repeat: bool },
}

const HOTKEY_ID: i32 = 0x4d4c;

/// A shortcut for Ultra: Ctrl+Alt (+Shift), and a key.
#[derive(Clone, Copy)]
struct Hotkey {
    shift: bool,
    vk: u32,
    code: &'static str,
    label: &'static str,
}

/// In order of preference; MiniLink uses the first one no other app has registered.
const HOTKEYS: [Hotkey; 3] = [
    Hotkey { shift: false, vk: 0x0D, code: "Enter", label: "Ctrl+Alt+Enter" },
    Hotkey { shift: true, vk: 0x0D, code: "Enter", label: "Ctrl+Alt+Shift+Enter" },
    Hotkey { shift: false, vk: 0x55, code: "KeyU", label: "Ctrl+Alt+U" },
];
static CHOSEN: AtomicUsize = AtomicUsize::new(usize::MAX);
const CAPTURE_ON: u32 = WM_APP + 1;
const CAPTURE_OFF: u32 = WM_APP + 2;

static THREAD: AtomicU32 = AtomicU32::new(0);
static CAPTURING: AtomicBool = AtomicBool::new(false);
static EVENTS: OnceLock<mpsc::Sender<Event>> = OnceLock::new();

/// Keys the hook has taken while capturing, and which modifiers are down.
struct Keys {
    /// The shortcut that leaves Ultra.
    exit: Hotkey,
    held: HashSet<&'static str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
    /// The shortcut's key is down (it never reaches the Mac).
    hotkey: bool,
}

impl Keys {
    fn new(exit: Hotkey) -> Self {
        Keys { exit, held: HashSet::new(), ctrl: false, alt: false, shift: false, hotkey: false }
    }
}

thread_local! {
    static KEYS: RefCell<Keys> = RefCell::new(Keys::new(HOTKEYS[0]));
}

/// The shortcut that turns Ultra on and off, or None if every choice is taken (or it isn't set
/// up yet): then only the Ultra button goes in, and Ctrl+Alt+Enter still comes out.
pub fn hotkey() -> Option<&'static str> {
    HOTKEYS.get(CHOSEN.load(Ordering::SeqCst)).map(|h| h.label)
}

fn exit_hotkey() -> Hotkey {
    HOTKEYS.get(CHOSEN.load(Ordering::SeqCst)).copied().unwrap_or(HOTKEYS[0])
}

/// Starts the hotkey's thread. `on_event` runs on a thread of its own, never inside the hook,
/// which Windows gives only a moment to answer.
pub fn start(on_event: impl Fn(Event) + Send + 'static, log: impl Fn(String) + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    if EVENTS.set(tx).is_err() {
        return;
    }
    std::thread::spawn(move || {
        for event in rx {
            on_event(event);
        }
    });
    std::thread::spawn(move || unsafe {
        THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        for (i, h) in HOTKEYS.iter().enumerate() {
            let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT | if h.shift { MOD_SHIFT } else { 0 };
            if RegisterHotKey(null_mut(), HOTKEY_ID, mods, h.vk) != 0 {
                CHOSEN.store(i, Ordering::SeqCst);
                break;
            }
            log(format!("ultra: {} belongs to another app", h.label));
        }
        let mut hook: HHOOK = null_mut();
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            match msg.message {
                WM_HOTKEY => send(Event::Toggle),
                CAPTURE_ON if hook.is_null() => {
                    KEYS.with(|k| *k.borrow_mut() = Keys::new(exit_hotkey()));
                    hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), GetModuleHandleW(null()), 0);
                    if hook.is_null() {
                        log("ultra: couldn't capture the keyboard; Windows keys stay with Windows".into());
                    } else {
                        log("ultra: keyboard captured; every key, the Windows key too, goes to the Mac".into());
                    }
                }
                CAPTURE_OFF if !hook.is_null() => {
                    UnhookWindowsHookEx(hook);
                    hook = null_mut();
                }
                _ => {}
            }
        }
    });
}

/// Starts or stops sending every key to the Mac (while MiniLink is the window in front).
pub fn capture(on: bool) {
    CAPTURING.store(on, Ordering::SeqCst);
    let thread = THREAD.load(Ordering::SeqCst);
    if thread != 0 {
        unsafe { PostThreadMessageW(thread, if on { CAPTURE_ON } else { CAPTURE_OFF }, 0, 0) };
    }
}

fn send(event: Event) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.send(event);
    }
}

fn minilink_in_front() -> bool {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        pid == GetCurrentProcessId()
    }
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && CAPTURING.load(Ordering::SeqCst) && minilink_in_front() {
        let k = &*(lparam as *const KBDLLHOOKSTRUCT);
        let down = wparam == WM_KEYDOWN as usize || wparam == WM_SYSKEYDOWN as usize;
        if let Some(name) = dom_code(k.vkCode, k.scanCode, k.flags & LLKHF_EXTENDED != 0) {
            if KEYS.with(|keys| keys.borrow_mut().take(name, down)) {
                return 1;
            }
        }
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}

impl Keys {
    /// Decides one key event; true means the hook keeps it from Windows.
    fn take(&mut self, name: &'static str, down: bool) -> bool {
        match name {
            "ControlLeft" | "ControlRight" => self.ctrl = down,
            "AltLeft" | "AltRight" => self.alt = down,
            "ShiftLeft" | "ShiftRight" => self.shift = down,
            _ => {}
        }
        if down {
            if name == self.exit.code && self.ctrl && self.alt && self.shift == self.exit.shift {
                if !self.hotkey {
                    self.hotkey = true;
                    send(Event::Toggle);
                }
                return true;
            }
            let repeat = !self.held.insert(name);
            send(Event::Key { code: name, down: true, repeat });
            true
        } else if name == self.exit.code && self.hotkey {
            self.hotkey = false;
            true
        } else if self.held.remove(name) {
            send(Event::Key { code: name, down: false, repeat: false });
            true
        } else {
            // Pressed before Ultra began: let Windows see it come back up.
            false
        }
    }
}

/// The browser's KeyboardEvent.code for a key, from its scan code (so it doesn't depend on the
/// keyboard layout), or None for keys that stay with Windows (volume, Print Screen and the like).
fn dom_code(vk: u32, scan: u32, extended: bool) -> Option<&'static str> {
    if vk == 0x90 {
        return Some("NumLock");
    }
    if vk == 0x13 {
        return None; // Pause shares NumLock's scan code
    }
    Some(match (extended, scan) {
        (false, 0x01) => "Escape",
        (false, 0x02) => "Digit1",
        (false, 0x03) => "Digit2",
        (false, 0x04) => "Digit3",
        (false, 0x05) => "Digit4",
        (false, 0x06) => "Digit5",
        (false, 0x07) => "Digit6",
        (false, 0x08) => "Digit7",
        (false, 0x09) => "Digit8",
        (false, 0x0A) => "Digit9",
        (false, 0x0B) => "Digit0",
        (false, 0x0C) => "Minus",
        (false, 0x0D) => "Equal",
        (false, 0x0E) => "Backspace",
        (false, 0x0F) => "Tab",
        (false, 0x10) => "KeyQ",
        (false, 0x11) => "KeyW",
        (false, 0x12) => "KeyE",
        (false, 0x13) => "KeyR",
        (false, 0x14) => "KeyT",
        (false, 0x15) => "KeyY",
        (false, 0x16) => "KeyU",
        (false, 0x17) => "KeyI",
        (false, 0x18) => "KeyO",
        (false, 0x19) => "KeyP",
        (false, 0x1A) => "BracketLeft",
        (false, 0x1B) => "BracketRight",
        (false, 0x1C) => "Enter",
        (false, 0x1D) => "ControlLeft",
        (false, 0x1E) => "KeyA",
        (false, 0x1F) => "KeyS",
        (false, 0x20) => "KeyD",
        (false, 0x21) => "KeyF",
        (false, 0x22) => "KeyG",
        (false, 0x23) => "KeyH",
        (false, 0x24) => "KeyJ",
        (false, 0x25) => "KeyK",
        (false, 0x26) => "KeyL",
        (false, 0x27) => "Semicolon",
        (false, 0x28) => "Quote",
        (false, 0x29) => "Backquote",
        (false, 0x2A) => "ShiftLeft",
        (false, 0x2B) => "Backslash",
        (false, 0x2C) => "KeyZ",
        (false, 0x2D) => "KeyX",
        (false, 0x2E) => "KeyC",
        (false, 0x2F) => "KeyV",
        (false, 0x30) => "KeyB",
        (false, 0x31) => "KeyN",
        (false, 0x32) => "KeyM",
        (false, 0x33) => "Comma",
        (false, 0x34) => "Period",
        (false, 0x35) => "Slash",
        (false, 0x36) => "ShiftRight",
        (false, 0x37) => "NumpadMultiply",
        (false, 0x38) => "AltLeft",
        (false, 0x39) => "Space",
        (false, 0x3A) => "CapsLock",
        (false, 0x3B) => "F1",
        (false, 0x3C) => "F2",
        (false, 0x3D) => "F3",
        (false, 0x3E) => "F4",
        (false, 0x3F) => "F5",
        (false, 0x40) => "F6",
        (false, 0x41) => "F7",
        (false, 0x42) => "F8",
        (false, 0x43) => "F9",
        (false, 0x44) => "F10",
        (false, 0x47) => "Numpad7",
        (false, 0x48) => "Numpad8",
        (false, 0x49) => "Numpad9",
        (false, 0x4A) => "NumpadSubtract",
        (false, 0x4B) => "Numpad4",
        (false, 0x4C) => "Numpad5",
        (false, 0x4D) => "Numpad6",
        (false, 0x4E) => "NumpadAdd",
        (false, 0x4F) => "Numpad1",
        (false, 0x50) => "Numpad2",
        (false, 0x51) => "Numpad3",
        (false, 0x52) => "Numpad0",
        (false, 0x53) => "NumpadDecimal",
        (false, 0x56) => "IntlBackslash",
        (false, 0x57) => "F11",
        (false, 0x58) => "F12",
        (false, 0x64) => "F13",
        (false, 0x65) => "F14",
        (false, 0x66) => "F15",
        (false, 0x67) => "F16",
        (false, 0x68) => "F17",
        (false, 0x69) => "F18",
        (false, 0x6A) => "F19",
        (false, 0x6B) => "F20",
        (true, 0x1C) => "NumpadEnter",
        (true, 0x1D) => "ControlRight",
        (true, 0x35) => "NumpadDivide",
        (true, 0x38) => "AltRight",
        (true, 0x47) => "Home",
        (true, 0x48) => "ArrowUp",
        (true, 0x49) => "PageUp",
        (true, 0x4B) => "ArrowLeft",
        (true, 0x4D) => "ArrowRight",
        (true, 0x4F) => "End",
        (true, 0x50) => "ArrowDown",
        (true, 0x51) => "PageDown",
        (true, 0x52) => "Insert",
        (true, 0x53) => "Delete",
        (true, 0x5B) => "MetaLeft",
        (true, 0x5C) => "MetaRight",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_keys_by_scan_code() {
        assert_eq!(dom_code(0x41, 0x1E, false), Some("KeyA"));
        assert_eq!(dom_code(0x5B, 0x5B, true), Some("MetaLeft"));
        assert_eq!(dom_code(0x26, 0x48, true), Some("ArrowUp"));
        assert_eq!(dom_code(0x68, 0x48, false), Some("Numpad8"));
        assert_eq!(dom_code(0x90, 0x45, true), Some("NumLock"));
        // Windows' fake Shift around the arrow keys, and Print Screen, stay with Windows.
        assert_eq!(dom_code(0x10, 0x2A, true), None);
        assert_eq!(dom_code(0x2C, 0x37, true), None);
    }

    #[test]
    fn leaves_keys_pressed_before_ultra_to_windows() {
        let mut k = Keys::new(HOTKEYS[0]);
        // Ctrl was already down when Ultra began: its release goes to Windows.
        assert!(!k.take("ControlLeft", false));
        assert!(k.take("KeyA", true));
        assert!(k.take("KeyA", true)); // auto-repeat
        assert!(k.take("KeyA", false));
        assert!(!k.held.contains("KeyA"));
    }

    #[test]
    fn the_hotkey_toggles_instead_of_reaching_the_mac() {
        let mut k = Keys::new(HOTKEYS[0]);
        assert!(k.take("ControlLeft", true));
        assert!(k.take("AltLeft", true));
        assert!(k.take("Enter", true));
        assert!(k.hotkey && !k.held.contains("Enter"));
        assert!(k.take("Enter", false));
        assert!(!k.hotkey);
        // With Shift held it's a different shortcut, so Ctrl+Alt+Shift+Enter goes to the Mac.
        let mut k = Keys::new(HOTKEYS[0]);
        for key in ["ControlLeft", "AltLeft", "ShiftLeft", "Enter"] {
            assert!(k.take(key, true));
        }
        assert!(!k.hotkey && k.held.contains("Enter"));
    }
}
