#![cfg_attr(not(windows), allow(dead_code))]
//! Input shield for the AI task's Agent window (revived in 0.7.33, scoped to that window).
//!
//! Why a low-level mouse hook instead of a child overlay window: a transparent Win32 child
//! needs `WS_EX_LAYERED`, and creating / enabling a layered child window under CEF's top-level
//! window fails in this shell (CreateWindowExW returns NULL / SetLayeredWindowAttributes
//! fails), while a CEF Views overlay swallows input for the whole window (see `pill.rs`).
//! A `WH_MOUSE_LL` hook on the UI thread sees every mouse event before it is dispatched:
//! button / wheel events that land on the locked Agent window's page content are discarded,
//! everything else (that window's bottom bar, tab strip, address bar, the user's main
//! window, other apps) passes through untouched.
//!
//! Scope (0.7.33): only the Agent task window for `control_state.task_space`, and only its
//! page content rect (`content.bounds_in_screen()` in physical screen pixels, the bottom
//! ownership bar and top chrome are outside it). The hit must belong to that top-level
//! window (`GetAncestor(WindowFromPoint(pt), GA_ROOT) == owner`) and be a page class
//! (`PAGE_CLASSES`); a hit on the user's main window is never blocked.
//!
//! Feedback (never a silent swallow): a top-level click-through hint bubble follows the
//! cursor over the locked page (`bubble::show_hint` / `hide_hint`; the main-window action
//! bubble is a child of the main window and cannot sit over another top-level window), and
//! the Agent window's bottom bar flashes `Agent 正在控制 · 点「接管」解锁` for ~1.6 s
//! (`note_shield_block` in `main.rs`).
//!
//! Visibility is driven by `main.rs::apply_control_ui`: armed only in mode 1 (Busy) of an
//! Agent task Space, disarmed for mode 2/3/4/5, on task end, on closing the Agent window and
//! whenever no Agent window exists. UI thread only.

/// Shown next to the cursor while the page is locked (mirrors ego's "Agent 正在控制").
pub const HINT_TEXT: &str = "Agent 正在控制 · 点「接管」可自己操作";

/// Window classes that mean "the click is landing on page content".
pub const PAGE_CLASSES: [&str; 4] = [
    "Chrome_RenderWidgetHostHWND",
    "Chrome_WidgetWin_1",
    "Chrome_WidgetWin_0",
    "Intermediate D3D Window",
];

/// Pure hit test — no Win32 calls, unit-tested on every platform.
///
/// `pt` and `rect` are physical screen pixels (`rect` = the locked Agent window's page
/// content area); `owner` is that window's top-level HWND; `hit_root` is the top-level HWND
/// of the window under the cursor (`GetAncestor(WindowFromPoint(pt), GA_ROOT)`) and
/// `hit_class` that window's class name. Blocked only when the point is inside the page
/// rect, the hit belongs to the owned Agent window (so the user's main window can never be
/// blocked) and the hit is a page class.
pub fn blocks_point(
    pt: (i32, i32),
    rect: (i32, i32, i32, i32),
    owner: isize,
    hit_root: isize,
    hit_class: &str,
) -> bool {
    let (rx, ry, rw, rh) = rect;
    if rw <= 0 || rh <= 0 || owner == 0 || hit_root == 0 || hit_root != owner {
        return false;
    }
    let (x, y) = pt;
    if x < rx || y < ry || x >= rx + rw || y >= ry + rh {
        return false;
    }
    PAGE_CLASSES.contains(&hit_class)
}

/// 0.7.36: keyboard shield decision for keys aimed at the locked Agent window's page.
///
/// While the AI owns the Agent page the renderer must not receive keystrokes — but with an
/// input method active (Windows TSF: Chinese IME / `VK_PROCESSKEY` 0xE5) the IME turns the raw
/// keystrokes into committed text **before** any window procedure or CEF key handler sees
/// them, so a CEF-level lock cannot stop it (measured: locked typing leaked `abc` → `abcxyz`).
/// Swallowing the key in the `WH_KEYBOARD_LL` hook stops it before the IME gets it.
///
/// Never swallowed: modifier keys themselves, Esc, F1–F24, and any key held with Ctrl or Alt
/// (shell shortcuts such as Ctrl+F/H/J/P/N, Ctrl+Shift+T, zoom, F11, Alt+F4 keep working, and
/// the CEF key handler still decides what happens to them on the locked page). `ctrl_or_alt`
/// is true when either modifier is down; `vk` is the virtual-key code.
pub fn key_swallowed_on_locked_page(vk: u32, ctrl_or_alt: bool) -> bool {
    // modifiers, Esc, F1..F24 and Ctrl/Alt combos pass through to the CEF key handler
    let passthrough = ctrl_or_alt
        || matches!(
            vk,
            0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5 | 0x1B | 0x70..=0x87
        );
    !passthrough
}

#[cfg(not(windows))]
pub fn update(_show: bool, _rect: Option<(i32, i32, i32, i32)>, _owner: Option<isize>) {}

#[cfg(not(windows))]
pub fn armed() -> Option<((i32, i32, i32, i32), isize)> {
    None
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetAncestor, GetClassNameW, GetForegroundWindow, SetWindowsHookExW,
        UnhookWindowsHookEx, WindowFromPoint, GA_ROOT, KBDLLHOOKSTRUCT, MSLLHOOKSTRUCT,
        WH_KEYBOARD_LL, WH_MOUSE_LL,
    };

    const WM_KEYDOWN: u32 = 0x0100;
    const WM_KEYUP: u32 = 0x0101;
    const WM_SYSKEYDOWN: u32 = 0x0104;
    const WM_SYSKEYUP: u32 = 0x0105;

    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_RBUTTONDBLCLK: u32 = 0x0206;
    const WM_MBUTTONDOWN: u32 = 0x0207;
    const WM_MBUTTONUP: u32 = 0x0208;
    const WM_MBUTTONDBLCLK: u32 = 0x0209;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const WM_XBUTTONDOWN: u32 = 0x020B;
    const WM_XBUTTONUP: u32 = 0x020C;
    const WM_MOUSEHWHEEL: u32 = 0x020E;

    /// Minimum interval between two hint reposition calls while the cursor moves.
    const HINT_MOVE_MS: u64 = 30;
    /// Minimum interval between two `blocked at` log lines / bar flashes.
    const BLOCK_LOG_MS: u64 = 1000;

    struct Shield {
        hook: isize,
        kbd_hook: isize,
        visible: bool,
        /// Physical-pixel screen rect of the locked Agent window's page content area.
        rect: (i32, i32, i32, i32),
        /// Top-level HWND of the locked Agent window (0 = none).
        owner: isize,
        hint_on: bool,
        last_hint_ms: u64,
        last_log_ms: u64,
    }

    unsafe impl Send for Shield {}

    static SHIELD: Mutex<Option<Shield>> = Mutex::new(None);

    fn now_ms() -> u64 {
        use std::sync::OnceLock;
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    /// Arm the mouse shield over the given physical-pixel **screen** rect for `owner` (the
    /// Agent task window's top-level HWND), or disarm when `show` is false / the rect or
    /// owner is missing. UI thread only.
    pub fn update(show: bool, rect: Option<(i32, i32, i32, i32)>, owner: Option<isize>) {
        let owner = owner.unwrap_or(0);
        let want = show && owner != 0 && rect.map(|(_, _, w, h)| w > 0 && h > 0).unwrap_or(false);
        let mut hide_hint = false;
        {
            let mut guard = SHIELD.lock().unwrap();
            let s = guard.get_or_insert_with(|| Shield {
                hook: 0,
                kbd_hook: 0,
                visible: false,
                rect: (0, 0, 0, 0),
                owner: 0,
                hint_on: false,
                last_hint_ms: 0,
                last_log_ms: 0,
            });
            if want {
                let (x, y, w, h) = rect.unwrap();
                let now = now_ms();
                let was_visible = s.visible;
                let owner_changed = s.owner != owner;
                let moved = s.rect != (x, y, w, h);
                s.rect = (x, y, w, h);
                s.owner = owner;
                s.visible = true;
                if s.hook == 0 {
                    let h = unsafe {
                        SetWindowsHookExW(
                            WH_MOUSE_LL,
                            Some(mouse_hook),
                            GetModuleHandleW(std::ptr::null()),
                            0,
                        )
                    };
                    s.hook = h as isize;
                    if s.hook == 0 {
                        crate::rmb_log!("[rmb-shield] SetWindowsHookExW(WH_MOUSE_LL) failed");
                    }
                }
                if s.kbd_hook == 0 {
                    let h = unsafe {
                        SetWindowsHookExW(
                            WH_KEYBOARD_LL,
                            Some(keyboard_hook),
                            GetModuleHandleW(std::ptr::null()),
                            0,
                        )
                    };
                    s.kbd_hook = h as isize;
                    if s.kbd_hook == 0 {
                        crate::rmb_log!("[rmb-shield] SetWindowsHookExW(WH_KEYBOARD_LL) failed");
                    }
                }
                if !was_visible || owner_changed || (moved && now.saturating_sub(s.last_log_ms) >= 500) {
                    s.last_log_ms = now;
                    crate::rmb_log!("[rmb-shield] arm rect=({x},{y},{w},{h}) owner=0x{owner:x}");
                }
            } else {
                let was = s.visible || s.hook != 0;
                hide_hint = s.hint_on;
                s.visible = false;
                s.owner = 0;
                s.hint_on = false;
                if s.hook != 0 {
                    unsafe {
                        UnhookWindowsHookEx(s.hook as _);
                    }
                    s.hook = 0;
                }
                if s.kbd_hook != 0 {
                    unsafe {
                        UnhookWindowsHookEx(s.kbd_hook as _);
                    }
                    s.kbd_hook = 0;
                }
                if was {
                    crate::rmb_log!("[rmb-shield] disarm");
                }
            }
        }
        if hide_hint {
            crate::bubble::hide_hint();
        }
    }

    /// The armed page rect (physical screen px) and owning Agent window HWND, if armed.
    /// Used by the debug-only `/control/dev/shield` route (tests / diagnostics).
    pub fn armed() -> Option<((i32, i32, i32, i32), isize)> {
        let guard = SHIELD.lock().unwrap();
        match guard.as_ref() {
            Some(s) if s.visible && s.hook != 0 => Some((s.rect, s.owner)),
            _ => None,
        }
    }

    fn window_class(hwnd: HWND) -> String {
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), 64) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }

    /// Is the screen point `pt` a click aimed at the locked Agent window's page content?
    unsafe fn blocked_at(pt: POINT) -> bool {
        let (visible, rect, owner) = {
            let guard = SHIELD.lock().unwrap();
            match guard.as_ref() {
                Some(s) if s.visible && s.hook != 0 => (true, s.rect, s.owner),
                _ => (false, (0, 0, 0, 0), 0),
            }
        };
        if !visible {
            return false;
        }
        let hit = WindowFromPoint(pt);
        if hit.is_null() {
            return false;
        }
        let root = GetAncestor(hit, GA_ROOT);
        let cls = window_class(hit);
        blocks_point((pt.x, pt.y), rect, owner, root as isize, cls.as_str())
    }

    /// Follow the cursor with the hint bubble (rate-limited so a move storm stays cheap).
    unsafe fn show_hint(pt: POINT) {
        let now = now_ms();
        let go = {
            let mut guard = SHIELD.lock().unwrap();
            let Some(s) = guard.as_mut() else {
                return;
            };
            s.hint_on = true;
            if now.saturating_sub(s.last_hint_ms) < HINT_MOVE_MS {
                false
            } else {
                s.last_hint_ms = now;
                true
            }
        };
        if go {
            crate::bubble::show_hint(pt.x + 16, pt.y + 20, HINT_TEXT);
        }
    }

    unsafe fn hide_hint() {
        let was = {
            let mut guard = SHIELD.lock().unwrap();
            match guard.as_mut() {
                Some(s) if s.hint_on => {
                    s.hint_on = false;
                    true
                }
                _ => false,
            }
        };
        if was {
            crate::bubble::hide_hint();
        }
    }

    unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code < 0 || lparam == 0 {
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        let msg = wparam as u32;
        let info = &*(lparam as *const MSLLHOOKSTRUCT);
        let is_move = msg == WM_MOUSEMOVE;
        let is_button = matches!(
            msg,
            WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_LBUTTONDBLCLK
                | WM_RBUTTONDOWN
                | WM_RBUTTONUP
                | WM_RBUTTONDBLCLK
                | WM_MBUTTONDOWN
                | WM_MBUTTONUP
                | WM_MBUTTONDBLCLK
                | WM_MOUSEWHEEL
                | WM_XBUTTONDOWN
                | WM_XBUTTONUP
                | WM_MOUSEHWHEEL
        );
        if !is_move && !is_button {
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        if blocked_at(info.pt) {
            show_hint(info.pt);
            if is_button {
                let now = now_ms();
                let log = {
                    let mut guard = SHIELD.lock().unwrap();
                    match guard.as_mut() {
                        Some(s) if now.saturating_sub(s.last_log_ms) >= BLOCK_LOG_MS => {
                            s.last_log_ms = now;
                            true
                        }
                        _ => false,
                    }
                };
                if log {
                    crate::rmb_log!(
                        "[rmb-shield] blocked at ({},{}) msg=0x{msg:04x}",
                        info.pt.x,
                        info.pt.y
                    );
                }
                // Never a silent swallow: flash the hint on the Agent window's bottom bar.
                crate::note_shield_block();
                // Swallow the button / wheel event: nothing reaches the page beneath.
                return 1;
            }
        } else if is_move {
            hide_hint();
        }
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }

    /// 0.7.36: `WH_KEYBOARD_LL` — swallow keystrokes aimed at the locked Agent page before the
    /// IME (TSF) can turn them into text. Passes everything that is not aimed at the locked
    /// window, and everything typed into the Agent window's address bar (`View::has_focus`),
    /// so the chrome keeps its IME while the page is locked.
    unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code < 0 || lparam == 0 {
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        let msg = wparam as u32;
        if !matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        let (visible, owner) = {
            let guard = SHIELD.lock().unwrap();
            match guard.as_ref() {
                Some(s) if s.visible && s.kbd_hook != 0 => (true, s.owner),
                _ => (false, 0),
            }
        };
        if !visible || owner == 0 {
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        let fg = GetForegroundWindow();
        if fg.is_null() || fg as isize != owner {
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        // The address bar (or another CEF Views text field in that window) has focus: let the
        // keys through so the chrome keeps its IME.
        if crate::agent_chrome_text_focused() {
            // Keys typed into the Agent window's chrome (address bar) while its page is locked:
            // pass them through, and say so (rate-limited) so the真机 log shows the red line
            // "地址栏照常可用" is honoured.
            let now = now_ms();
            let vk = (*(lparam as *const KBDLLHOOKSTRUCT)).vkCode;
            let log = {
                let mut guard = SHIELD.lock().unwrap();
                match guard.as_mut() {
                    Some(s) if now.saturating_sub(s.last_log_ms) >= BLOCK_LOG_MS => {
                        s.last_log_ms = now;
                        true
                    }
                    _ => false,
                }
            };
            if log {
                crate::rmb_log!("[rmb-shield] key passed to chrome focus vk=0x{vk:02x} msg=0x{msg:04x}");
            }
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        let info = &*(lparam as *const KBDLLHOOKSTRUCT);
        let vk = info.vkCode;
        let ctrl_or_alt = (GetAsyncKeyState(0x11) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(0x12) as u16 & 0x8000) != 0;
        if !key_swallowed_on_locked_page(vk, ctrl_or_alt) {
            return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
        }
        let now = now_ms();
        let log = {
            let mut guard = SHIELD.lock().unwrap();
            match guard.as_mut() {
                Some(s) if now.saturating_sub(s.last_log_ms) >= BLOCK_LOG_MS => {
                    s.last_log_ms = now;
                    true
                }
                _ => false,
            }
        };
        if log {
            crate::rmb_log!("[rmb-shield] key blocked at locked page vk=0x{vk:02x} msg=0x{msg:04x}");
            // Never a silent swallow: flash the hint on the Agent window's pill (≤ once a
            // second, so key repeat cannot flood the UI task queue).
            crate::note_shield_block();
        }
        // Swallow before the message is posted: no WM_KEYDOWN / WM_CHAR / IME composition.
        1
    }
}

#[cfg(windows)]
pub use win::{armed, update};

#[cfg(test)]
mod tests {
    use super::key_swallowed_on_locked_page;

    #[test]
    fn keyboard_shield_swallows_text_keys_but_keeps_shortcuts_and_modifiers() {
        // printable keys, space, enter, backspace, tab, arrows, numpad: swallowed
        for vk in [0x41, 0x5A, 0x30, 0x20, 0x0D, 0x08, 0x09, 0x25, 0x28, 0x60, 0xE5] {
            assert!(key_swallowed_on_locked_page(vk, false), "vk=0x{vk:02x}");
            // Ctrl/Alt combos pass to the CEF key handler (shortcuts first, then the lock)
            assert!(!key_swallowed_on_locked_page(vk, true), "vk=0x{vk:02x} with ctrl/alt");
        }
        // modifiers themselves, Esc and F1..F24 always pass
        for vk in [0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA4, 0x1B, 0x70, 0x7A, 0x87] {
            assert!(!key_swallowed_on_locked_page(vk, false), "vk=0x{vk:02x}");
        }
    }
}
