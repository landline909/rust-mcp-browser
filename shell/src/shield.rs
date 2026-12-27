#![allow(dead_code)]
// 0.7.28: the mouse shield is no longer armed (AI drives its own Agent window); kept for reference.
//! Blocks the user's mouse clicks on the page while the AI is driving the browser
//! (ego behaviour: clicks do nothing until the user clicks 「接管」).
//!
//! Why a low-level mouse hook instead of a child overlay window: a transparent Win32 child
//! needs `WS_EX_LAYERED`, and creating / enabling a layered child window under CEF's top-level
//! window fails in this shell (CreateWindowExW returns NULL / SetLayeredWindowAttributes
//! fails), while a CEF Views overlay swallows input for the whole window (see `pill.rs`).
//! A `WH_MOUSE_LL` hook on the UI thread sees every mouse event before it is dispatched:
//! button / wheel events that land on the page area are discarded, everything else (tab bar,
//! address bar, task bar pill, Space preview card, other apps) passes through untouched.
//!
//! While the cursor is over the locked page a small hint bubble follows it
//! ("Agent 正在控制 · 点「接管」可自己操作") so dead clicks never look like a freeze.
//!
//! Visibility is driven by `main.rs::apply_control_ui`: on while Busy, off after
//! 接管 / 终止 / 完成. UI thread only.

#![cfg(windows)]

use std::sync::Mutex;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetClassNameW, SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint,
    MSLLHOOKSTRUCT, WH_MOUSE_LL,
};

/// Shown next to the cursor while the page is locked (mirrors ego's "Agent 正在控制").
pub const HINT_TEXT: &str = "Agent 正在控制 · 点「接管」可自己操作";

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

/// Window classes that mean "the click is landing on page content".
const PAGE_CLASSES: [&str; 4] = [
    "Chrome_RenderWidgetHostHWND",
    "Chrome_WidgetWin_1",
    "Chrome_WidgetWin_0",
    "Intermediate D3D Window",
];

struct Shield {
    parent: HWND,
    hook: isize,
    visible: bool,
    /// Physical-pixel rect inside the parent's client area (the page content region).
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hint_on: bool,
}

unsafe impl Send for Shield {}

static SHIELD: Mutex<Option<Shield>> = Mutex::new(None);

/// Remember the main window; the hook itself is armed on demand by `update`.
pub fn init(parent: isize) {
    let parent = parent as HWND;
    if parent.is_null() {
        return;
    }
    *SHIELD.lock().unwrap() = Some(Shield {
        parent,
        hook: 0,
        visible: false,
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        hint_on: false,
    });
}

/// Arm the mouse shield over the given physical-pixel client rect (x, y, w, h), or disarm.
/// UI thread only.
pub fn update(show: bool, rect: Option<(i32, i32, i32, i32)>) {
    let mut hide_hint = false;
    {
        let mut guard = SHIELD.lock().unwrap();
        let Some(s) = guard.as_mut() else {
            return;
        };
        let want = show && rect.map(|(x, y, w, h)| w > 0 && h > 0 && x >= 0 && y >= 0).unwrap_or(false);
        if want {
            let (x, y, w, h) = rect.unwrap();
            s.x = x;
            s.y = y;
            s.w = w;
            s.h = h;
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
        } else {
            s.visible = false;
            hide_hint = s.hint_on;
            s.hint_on = false;
            if s.hook != 0 {
                unsafe {
                    UnhookWindowsHookEx(s.hook as _);
                }
                s.hook = 0;
            }
        }
    }
    if hide_hint {
        crate::bubble::hide();
    }
}

/// True while the mouse shield is armed (used by tests / diagnostics).
pub fn is_visible() -> bool {
    SHIELD.lock().unwrap().as_ref().map(|s| s.visible).unwrap_or(false)
}

/// Disarm the shield without touching a transient pointer bubble the AI may be showing.
pub fn hide() {
    update(false, None);
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), 64) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Is the screen point `pt` a click aimed at page content (inside the content rect and
/// actually over the render widget / main window, not over the pill, preview card, dialogs
/// or another app)?
unsafe fn blocked_at(pt: POINT) -> bool {
    let (parent, rect, visible) = {
        let guard = SHIELD.lock().unwrap();
        match guard.as_ref() {
            Some(s) if s.visible && s.hook != 0 => (s.parent, (s.x, s.y, s.w, s.h), true),
            _ => (std::ptr::null_mut(), (0, 0, 0, 0), false),
        }
    };
    if !visible {
        return false;
    }
    let mut p = pt;
    if ScreenToClient(parent, &mut p) == 0 {
        return false;
    }
    let (rx, ry, rw, rh) = rect;
    if p.x < rx || p.y < ry || p.x >= rx + rw || p.y >= ry + rh {
        return false;
    }
    let hit = WindowFromPoint(pt);
    if hit.is_null() {
        return false;
    }
    let cls = window_class(hit);
    PAGE_CLASSES.contains(&cls.as_str())
}

/// Place / refresh the hint bubble next to the cursor (screen point `pt`).
unsafe fn show_hint(pt: POINT) {
    let parent = {
        let mut guard = SHIELD.lock().unwrap();
        let Some(s) = guard.as_mut() else {
            return;
        };
        s.hint_on = true;
        s.parent
    };
    let mut p = pt;
    if ScreenToClient(parent, &mut p) == 0 {
        return;
    }
    let scale = crate::pill::dpi_scale();
    if scale <= 0.0 {
        return;
    }
    let (bw, bh) = crate::bubble::measure(HINT_TEXT);
    let (cw, ch) = crate::pill::client_size().unwrap_or((0, 0));
    let mut x = (p.x as f32 / scale).round() as i32 + 16;
    let mut y = (p.y as f32 / scale).round() as i32 + 20;
    let max_x = (cw as f32 / scale).round() as i32 - bw - 6;
    let max_y = (ch as f32 / scale).round() as i32 - bh - 6;
    if max_x > 0 && x > max_x {
        x = max_x;
    }
    if max_y > 0 && y > max_y {
        y = max_y;
    }
    crate::rmb_log!("[rmb-shield] hint pt=({},{}) client=({},{}) scale={} bubble=({},{})", pt.x, pt.y, p.x, p.y, scale, x, y);
    crate::bubble::show(x.max(4), y.max(4), HINT_TEXT);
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
            // Swallow the button / wheel event: nothing reaches the page beneath.
            return 1;
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}
