#![cfg_attr(not(windows), allow(dead_code))]
//! 0.7.36: character-input lock for the AI-controlled Agent task window (mode 1 Busy).
//!
//! Why: 0.7.33 swallowed only the page `keydown` (`RmbKeyboardHandler::on_pre_key_event` →
//! `page_key_locked(browser_id)` → 1). Measured on Windows 150% DPI: while locked, typing
//! `xyz` left the page's `keydown` counter `K` untouched but `input.value` grew to `abcxyz` —
//! Windows turns every keystroke into a **separate `WM_CHAR`** (and IME turns composition
//! into `WM_IME_*`), and that character path was never swallowed, so text landed in whatever
//! form the AI was filling in.
//!
//! Two layers, both strictly limited to the Agent task Space:
//!
//! * `main.rs::RmbInputHandler` (CEF 158 `cef_input_handler_t`, the unified input handler that
//!   runs before `RmbKeyboardHandler`): drops `CHAR` / `KEYUP` aimed at a page of the locked
//!   Space, so the renderer never sees the character event (keydown stays with the 0.7.33
//!   keyboard handler so the shell shortcuts still run first).
//! * this module (Windows): subclasses the **page render window** of the Agent task window
//!   (children of that window whose class is a `shield::PAGE_CLASSES` entry and which sit
//!   inside its page content rect) and drops `WM_CHAR` / `WM_IME_*` / `WM_PASTE` while the
//!   lock is armed. This also covers the IME composition path, which reaches Chromium through
//!   the window's IME messages instead of the renderer input pipeline.
//!
//! Scope guarantees (red lines of 0.7.33 kept): the Agent window's own top-level HWND is
//! **never** subclassed, so the address bar / tab strip / bottom pill (CEF Views controls in
//! that window) keep every character they receive; the user's main window and every other
//! instance are untouched; and unbinding happens the moment the lock is released
//! (`apply_control_ui` calls `sync(false, None)`), so typing works again immediately.
//!
//! UI thread only. Pure decision helpers are unit-tested on every platform; `mod win` holds
//! the Win32 subclassing.

/// `WM_CHAR` — a keystroke's translated character.
pub const WM_CHAR: u32 = 0x0102;
/// `WM_DEADCHAR` — the dead-key half of an accented character.
pub const WM_DEADCHAR: u32 = 0x0103;
/// `WM_SYSCHAR` — character produced by an Alt+key combination.
pub const WM_SYSCHAR: u32 = 0x0106;
/// `WM_SYSDEADCHAR`.
pub const WM_SYSDEADCHAR: u32 = 0x0107;
/// `WM_UNICHAR` — Unicode character message.
pub const WM_UNICHAR: u32 = 0x0109;
/// `WM_IME_STARTCOMPOSITION` — IME composition begins.
pub const WM_IME_STARTCOMPOSITION: u32 = 0x010D;
/// `WM_IME_ENDCOMPOSITION`.
pub const WM_IME_ENDCOMPOSITION: u32 = 0x010E;
/// `WM_IME_COMPOSITION` — IME composition string / result (the committed text arrives here).
pub const WM_IME_COMPOSITION: u32 = 0x010F;
/// `WM_IME_CHAR` — a character produced by the IME.
pub const WM_IME_CHAR: u32 = 0x0286;
/// `WM_PASTE` — paste into a control.
pub const WM_PASTE: u32 = 0x0302;

/// Does this window message carry text into a page? (keyboard char / IME output / paste)
/// Pure; unit-tested. IME *context* messages (`WM_IME_SETCONTEXT` / `WM_IME_NOTIFY` /
/// `WM_IME_CONTROL` / `WM_IME_REQUEST`) are deliberately **not** here: dropping them would
/// break the IME state machine instead of the text.
pub fn is_char_input_message(msg: u32) -> bool {
    matches!(
        msg,
        WM_CHAR
            | WM_DEADCHAR
            | WM_SYSCHAR
            | WM_SYSDEADCHAR
            | WM_UNICHAR
            | WM_IME_STARTCOMPOSITION
            | WM_IME_ENDCOMPOSITION
            | WM_IME_COMPOSITION
            | WM_IME_CHAR
            | WM_PASTE
    )
}

/// The lock decision: character input is dropped only while the mode 1 lock is armed **and**
/// the message is aimed at an Agent page window. Pure; unit-tested (3 cases of the task
/// book: locked drop / unlocked pass / non-Agent-window pass).
pub fn char_lock_decision(is_locked: bool, is_agent_page_window: bool) -> bool {
    is_locked && is_agent_page_window
}

/// `char_lock_decision` + "is this message text-carrying" — the single test used by the
/// Win32 subclass proc. Pure; unit-tested.
pub fn drops_char_message(is_locked: bool, is_agent_page_window: bool, msg: u32) -> bool {
    char_lock_decision(is_locked, is_agent_page_window) && is_char_input_message(msg)
}

/// Is `child` (a child window rect, physical px) the page window of an Agent window whose
/// page content rect is `page`? True when the child does not reach above the page's top edge
/// (a child covering the top chrome — address bar / tab strip — starts higher) and at least
/// half of it overlaps the page rect. Pure; unit-tested. Order of the tuples is
/// `(x, y, width, height)`.
pub fn child_is_page_window(child: (i32, i32, i32, i32), page: (i32, i32, i32, i32)) -> bool {
    let (cx, cy, cw, ch) = child;
    let (px, py, pw, ph) = page;
    if cw <= 0 || ch <= 0 || pw <= 0 || ph <= 0 {
        return false;
    }
    // 2 px of rounding slack (DPI scaling), not more: the chrome sits ~32+ DIP above the page.
    if cy < py - 2 {
        return false;
    }
    let x0 = cx.max(px);
    let y0 = cy.max(py);
    let x1 = (cx + cw).min(px + pw);
    let y1 = (cy + ch).min(py + ph);
    if x1 <= x0 || y1 <= y0 {
        return false;
    }
    let overlap = (x1 - x0) as i64 * (y1 - y0) as i64;
    let area = cw as i64 * ch as i64;
    overlap * 2 >= area
}

#[cfg(not(windows))]
pub fn sync(_locked: bool, _target: Option<((i32, i32, i32, i32), isize)>) {}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, EnumChildWindows, GetClassNameW, GetWindowLongPtrW, GetWindowRect, IsWindow,
        SetWindowLongPtrW, GWLP_WNDPROC, WNDPROC,
    };

    /// Mode 1 lock state, read by the subclass proc (kept out of the `BOUND` mutex so the
    /// proc never has to wait for anything).
    static LOCKED: AtomicBool = AtomicBool::new(false);
    /// Log the first dropped message of each arming so the真机 log shows the drop happened.
    static LOGGED_DROP: AtomicBool = AtomicBool::new(true);
    /// `(hwnd, previous wndproc)` of the windows we subclassed. Only ever touched by `sync` on
    /// the UI thread and read lock-free-ish inside the proc; never held across a dispatch.
    static BOUND: Mutex<Vec<(isize, isize)>> = Mutex::new(Vec::new());

    unsafe fn class_of(hwnd: HWND) -> String {
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, buf.as_mut_ptr(), 64).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }

    unsafe fn window_rect(hwnd: HWND) -> (i32, i32, i32, i32) {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r) != 0 {
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        } else {
            (0, 0, 0, 0)
        }
    }

    struct EnumState {
        page: (i32, i32, i32, i32),
        out: Vec<isize>,
    }

    unsafe extern "system" fn enum_child(hwnd: HWND, lparam: LPARAM) -> i32 {
        let st = &mut *(lparam as *mut EnumState);
        let class = class_of(hwnd);
        if crate::shield::PAGE_CLASSES.contains(&class.as_str())
            && child_is_page_window(window_rect(hwnd), st.page)
        {
            st.out.push(hwnd as isize);
        }
        1
    }

    /// Page-class children of the Agent window that sit inside its page content rect.
    unsafe fn page_children(agent_hwnd: HWND, page: (i32, i32, i32, i32)) -> Vec<isize> {
        let mut st = EnumState { page, out: Vec::new() };
        EnumChildWindows(agent_hwnd, Some(enum_child), &mut st as *mut EnumState as LPARAM);
        st.out
    }

    /// The window procedure we install (plain `WNDPROC`, no comctl32 needed).
    type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

    fn as_wndproc(ptr: isize) -> WNDPROC {
        if ptr == 0 {
            None
        } else {
            Some(unsafe { std::mem::transmute::<isize, WndProc>(ptr) })
        }
    }

    unsafe extern "system" fn char_subclass(
        hwnd: HWND,
        umsg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // The subclass is only ever installed on an Agent page window, so the second argument
        // is by construction true here.
        if drops_char_message(LOCKED.load(Ordering::Relaxed), true, umsg) {
            if !LOGGED_DROP.swap(true, Ordering::Relaxed) {
                crate::rmb_log!("[rmb-shield] char blocked at page window msg=0x{umsg:04x}");
            }
            return 0;
        }
        let prev = {
            let guard = BOUND.lock().unwrap();
            guard
                .iter()
                .find(|(h, _)| *h == hwnd as isize)
                .map(|(_, p)| *p)
                .unwrap_or(0)
        };
        match as_wndproc(prev) {
            Some(proc_ptr) => CallWindowProcW(Some(proc_ptr), hwnd, umsg, wparam, lparam),
            // Not ours (should not happen): nothing better to do than let Windows default.
            None => 0,
        }
    }

    /// Address of our window procedure as `SetWindowLongPtrW` / `GetWindowLongPtrW` see it.
    fn our_proc_isize() -> isize {
        char_subclass as WndProc as isize
    }

    /// Arm / disarm the character lock for the Agent task window. `locked` mirrors
    /// `agent_owns_input` (mode 1) and `target` is the same `(page_rect, agent_hwnd)` the
    /// mouse shield is armed with, so both locks share one single source of truth.
    ///
    /// Idempotent, call it as often as you like (the control poller already re-runs
    /// `apply_control_ui` every ~320 ms while a task is live): child windows are re-enumerated
    /// every time, new page windows (navigation / tab switch / window recreation) get bound,
    /// and anything that no longer qualifies is unbound. UI thread only.
    pub fn sync(locked: bool, target: Option<((i32, i32, i32, i32), isize)>) {
        let was_locked = LOCKED.swap(locked, Ordering::Relaxed);
        if was_locked != locked {
            LOGGED_DROP.store(!locked, Ordering::Relaxed);
        }
        let desired: Vec<isize> = match (locked, target) {
            (true, Some((page_rect, agent_hwnd))) if agent_hwnd != 0 => unsafe {
                page_children(agent_hwnd as HWND, page_rect)
            },
            _ => Vec::new(),
        };
        let mut bound = BOUND.lock().unwrap();
        let before = bound.len();
        // Unbind everything that is no longer a page window of the locked Agent window.
        bound.retain(|(h, prev)| {
            if desired.contains(h) {
                return true;
            }
            let hwnd = *h as HWND;
            if unsafe { IsWindow(hwnd) } != 0 {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, *prev);
                }
            }
            false
        });
        let mut bound_changed = was_locked != locked || bound.len() != before;
        for h in desired {
            let hwnd = h as HWND;
            match bound.iter().position(|(bh, _)| *bh == h) {
                Some(i) => {
                    // Self-heal: if something re-installed its own proc over ours, chain again.
                    let cur = unsafe { GetWindowLongPtrW(hwnd, GWLP_WNDPROC) };
                    if cur != our_proc_isize() {
                        let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, our_proc_isize()) };
                        if prev != 0 {
                            bound[i].1 = prev;
                            bound_changed = true;
                        }
                    }
                }
                None => {
                    let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, our_proc_isize()) };
                    if prev != 0 {
                        bound.push((h, prev));
                        bound_changed = true;
                        crate::rmb_log!(
                            "[rmb-shield] char lock bound hwnd=0x{h:x} class={}",
                            unsafe { class_of(hwnd) }
                        );
                    }
                }
            }
        }
        if bound_changed {
            crate::rmb_log!(
                "[rmb-shield] char lock {} windows={}",
                if locked { "armed" } else { "disarmed" },
                bound.len()
            );
        }
    }
}

#[cfg(windows)]
pub use win::sync;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_matrix() {
        // locked + Agent page window -> drop; everything else passes.
        assert!(char_lock_decision(true, true));
        assert!(!char_lock_decision(true, false));
        assert!(!char_lock_decision(false, true));
        assert!(!char_lock_decision(false, false));
    }

    #[test]
    fn char_messages_are_dropped_only_while_locked_on_the_agent_page() {
        for msg in [
            WM_CHAR,
            WM_SYSCHAR,
            WM_DEADCHAR,
            WM_SYSDEADCHAR,
            WM_UNICHAR,
            WM_IME_CHAR,
            WM_IME_STARTCOMPOSITION,
            WM_IME_COMPOSITION,
            WM_IME_ENDCOMPOSITION,
            WM_PASTE,
        ] {
            assert!(drops_char_message(true, true, msg), "locked+agent msg=0x{msg:04x}");
            assert!(!drops_char_message(false, true, msg), "unlocked msg=0x{msg:04x}");
            assert!(!drops_char_message(true, false, msg), "non-agent msg=0x{msg:04x}");
        }
    }

    #[test]
    fn non_char_messages_always_pass() {
        // keydown/keyup, mouse, IME context handling and plain window messages are untouched
        // (keydown is the 0.7.33 keyboard lock's job, and shell shortcuts must still see it).
        for msg in [
            0x0100, // WM_KEYDOWN
            0x0101, // WM_KEYUP
            0x0104, // WM_SYSKEYDOWN
            0x0200, // WM_MOUSEMOVE
            0x0281, // WM_IME_SETCONTEXT
            0x0282, // WM_IME_NOTIFY
            0x0283, // WM_IME_CONTROL
            0x0288, // WM_IME_REQUEST
            0x0000, // WM_NULL
        ] {
            assert!(!is_char_input_message(msg), "msg=0x{msg:04x}");
            assert!(!drops_char_message(true, true, msg), "msg=0x{msg:04x}");
        }
    }

    #[test]
    fn child_is_page_window_rules() {
        let page = (100, 200, 800, 600);
        // the page render window itself
        assert!(child_is_page_window((100, 200, 800, 600), page));
        // a slightly inset render window still counts
        assert!(child_is_page_window((100, 204, 800, 590), page));
        // a window-wide child (starts at the top of the client area, above the page) is chrome
        assert!(!child_is_page_window((100, 120, 800, 700), page));
        // something above the page (toolbar strip)
        assert!(!child_is_page_window((100, 160, 800, 40), page));
        // mostly outside the page rect
        assert!(!child_is_page_window((900, 200, 100, 600), page));
        // degenerate rects
        assert!(!child_is_page_window((0, 0, 0, 0), page));
        assert!(!child_is_page_window(page, (0, 0, 0, 0)));
    }
}
