//! Native GDI child window for the "user takeover" pill (bottom-right of the main window).
//!
//! Why not a CEF Views overlay (`Window::add_overlay_view`)? That overlay swallows mouse
//! input for the whole main window's Views layer: the address bar, toolbar buttons and
//! bookmark chips stop reacting to clicks (even while the overlay is hidden and even with
//! `can_activate = 0`). A plain Win32 child window only owns its own small rectangle, so
//! the rest of the browser keeps working.
//!
//! UI-thread only (created from `on_window_created`, repainted by `update` on the UI thread
//! and by the window procedure).

#![cfg(windows)]

use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateRoundRectRgn,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FillRgn,
    GetTextExtentPoint32W, GetDC, InvalidateRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, LoadCursorW, RegisterClassExW, SetCursor,
    SetWindowPos, ShowWindow, HTCLIENT, IDC_ARROW, IDC_HAND, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE,
    SW_SHOWNA, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WNDCLASSEXW,
};

const CLASS_NAME: &str = "RmbControlPill";
const STATUS_BUSY: &str = "AI 正在控制浏览器";
const STATUS_TAKEN: &str = "你已接手 · AI 已暂停";
const ACTION_HANDOFF: &str = "接手";
const ACTION_RESUME: &str = "交还 AI";

// COLORREF = 0x00BBGGRR
const COLOR_PILL_BG: u32 = 0x0024_2120; // #202124
const COLOR_ACTION_HOVER: u32 = 0x0045_3F3A; // #3A3F45
const COLOR_TEXT: u32 = 0x00FF_FFFF; // #FFFFFF
const COLOR_ACTION: u32 = 0x00F8_B48A; // #8AB4F8

struct Pill {
    parent: HWND,
    hwnd: HWND,
    dpi: u32,
    on_action: fn(),
    visible: bool,
    taken_over: bool,
    hover: bool,
    layout: Layout,
}

#[derive(Clone, Copy, Default)]
struct Layout {
    w: i32,
    h: i32,
    action_left: i32,
    action_right: i32,
    action_top: i32,
    action_bottom: i32,
    scale: f32,
}

// Only ever touched on the UI thread; the poller only calls `client_size()` (plain
// GetClientRect on the parent window, which is safe across threads).
unsafe impl Send for Pill {}

static PILL: Mutex<Option<Pill>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn class_registered() -> bool {
    static REG: OnceLock<bool> = OnceLock::new();
    *REG.get_or_init(|| unsafe {
        let name = wide(CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: GetModuleHandleW(std::ptr::null()),
            lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

/// Create the (hidden) pill as a child of `parent`. `on_action` runs on the UI thread when
/// the user clicks the action button ("接手" / "交还 AI").
pub fn init(parent: isize, on_action: fn()) {
    let parent = parent as HWND;
    if parent.is_null() || !class_registered() {
        return;
    }
    unsafe {
        let name = wide(CLASS_NAME);
        let title = wide("");
        let hwnd = CreateWindowExW(
            0,
            name.as_ptr(),
            title.as_ptr(),
            0x4000_0000, // WS_CHILD
            0,
            0,
            10,
            10,
            parent,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }
        let mut dpi = GetDpiForWindow(parent);
        if dpi == 0 {
            dpi = 96;
        }
        {
            let mut guard = PILL.lock().unwrap();
            *guard = Some(Pill {
                parent,
                hwnd,
                dpi,
                on_action,
                visible: false,
                taken_over: false,
                hover: false,
                layout: Layout::default(),
            });
        }
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Device pixel ratio of the main window (e.g. 1.5 at 150% scaling).
pub fn dpi_scale() -> f32 {
    PILL.lock()
        .unwrap()
        .as_ref()
        .map(|p| p.dpi as f32 / 96.0)
        .unwrap_or(1.0)
}

/// Parent client size, polled off-thread so the pill can follow window resizes.
pub fn client_size() -> Option<(i32, i32)> {
    let parent = PILL.lock().unwrap().as_ref().map(|p| p.parent)?;
    let mut r = RECT::default();
    let ok = unsafe { GetClientRect(parent, &mut r) };
    if ok == 0 {
        return None;
    }
    Some((r.right - r.left, r.bottom - r.top))
}

/// Show/hide the pill, update its labels and re-dock it bottom-right. UI thread only.
pub fn update(visible: bool, taken_over: bool) {
    let (hwnd, parent, layout) = {
        let mut guard = PILL.lock().unwrap();
        let Some(p) = guard.as_mut() else {
            return;
        };
        if p.taken_over != taken_over || p.layout.w == 0 {
            p.layout = compute_layout(
                p.dpi,
                if taken_over { STATUS_TAKEN } else { STATUS_BUSY },
                if taken_over { ACTION_RESUME } else { ACTION_HANDOFF },
            );
            p.taken_over = taken_over;
        }
        if p.visible != visible {
            p.visible = visible;
            if !visible {
                p.hover = false;
            }
        }
        (p.hwnd, p.parent, p.layout)
    };
    unsafe {
        let mut cr = RECT::default();
        GetClientRect(parent, &mut cr);
        let margin = (16.0 * layout.scale).round() as i32;
        let x = (cr.right - layout.w - margin).max(0);
        let y = (cr.bottom - layout.h - margin).max(0);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y,
            layout.w,
            layout.h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let radius = (10.0 * layout.scale).round() as i32;
        let rgn = CreateRoundRectRgn(0, 0, layout.w + 1, layout.h + 1, radius * 2, radius * 2);
        if !rgn.is_null() {
            SetWindowRgn(hwnd, rgn, 1);
        }
        ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE });
        if visible {
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }
}

fn compute_layout(dpi: u32, status: &str, action: &str) -> Layout {
    let scale = dpi as f32 / 96.0;
    let font_px = -((13.5 * scale).round() as i32);
    let (sw, aw) = measure_widths(font_px, status, action);
    let pad_l = (14.0 * scale).round() as i32;
    let gap = (10.0 * scale).round() as i32;
    let hpad = (9.0 * scale).round() as i32;
    let edge_r = (5.0 * scale).round() as i32;
    let h = (34.0 * scale).round() as i32;
    let action_box_w = aw + 2 * hpad;
    let action_left = pad_l + sw + gap;
    let action_right = action_left + action_box_w;
    let w = action_right + edge_r;
    let action_top = (5.0 * scale).round() as i32;
    Layout {
        w,
        h,
        action_left,
        action_right,
        action_top,
        action_bottom: h - action_top,
        scale,
    }
}

fn make_font(px: i32, weight: i32) -> windows_sys::Win32::Graphics::Gdi::HFONT {
    unsafe {
        CreateFontW(
            px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            wide("Microsoft YaHei UI").as_ptr(),
        )
    }
}

fn measure_widths(font_px: i32, status: &str, action: &str) -> (i32, i32) {
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        let font = make_font(font_px, FW_NORMAL as i32);
        let old = SelectObject(hdc, font);
        let mut sz = SIZE::default();
        let s = wide(status);
        GetTextExtentPoint32W(hdc, s.as_ptr(), -1, &mut sz);
        let sw = sz.cx;
        let mut sz2 = SIZE::default();
        let a = wide(action);
        GetTextExtentPoint32W(hdc, a.as_ptr(), -1, &mut sz2);
        let aw = sz2.cx;
        SelectObject(hdc, old);
        DeleteObject(font);
        ReleaseDC(std::ptr::null_mut(), hdc);
        (sw, aw)
    }
}

unsafe fn paint(hwnd: HWND) {
    let snap = {
        let guard = PILL.lock().unwrap();
        match guard.as_ref() {
            Some(p) if p.hwnd == hwnd => Some((p.layout, p.hover, p.taken_over)),
            _ => None,
        }
    };
    let Some((layout, hover, taken_over)) = snap else {
        return;
    };
    let (w, h) = (layout.w, layout.h);
    if w <= 0 || h <= 0 {
        return;
    }
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    if hdc.is_null() {
        return;
    }
    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem, bmp);

    let full = RECT { left: 0, top: 0, right: w, bottom: h };
    let bg = CreateSolidBrush(COLOR_PILL_BG);
    FillRect(mem, &full, bg);
    DeleteObject(bg);
    SetBkMode(mem, TRANSPARENT as i32);

    let scale = layout.scale;
    if hover {
        let hb = CreateSolidBrush(COLOR_ACTION_HOVER);
        let r = (8.0 * scale).round() as i32;
        let rgn = CreateRoundRectRgn(
            layout.action_left,
            layout.action_top,
            layout.action_right + 1,
            layout.action_bottom + 1,
            r * 2,
            r * 2,
        );
        if !rgn.is_null() {
            FillRgn(mem, rgn, hb);
            DeleteObject(rgn);
        }
        DeleteObject(hb);
    }

    let font_px = -((13.5 * scale).round() as i32);
    let status_font = make_font(font_px, FW_NORMAL as i32);
    let action_font = make_font(font_px, if hover { FW_SEMIBOLD as i32 } else { FW_NORMAL as i32 });
    let status = wide(if taken_over { STATUS_TAKEN } else { STATUS_BUSY });
    let action = wide(if taken_over { ACTION_RESUME } else { ACTION_HANDOFF });

    let old_font = SelectObject(mem, status_font);
    SetTextColor(mem, COLOR_TEXT);
    let mut sr = full;
    DrawTextW(mem, status.as_ptr(), -1, &mut sr, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);

    SelectObject(mem, action_font);
    SetTextColor(mem, COLOR_ACTION);
    let mut ar = RECT {
        left: layout.action_left,
        top: layout.action_top,
        right: layout.action_right,
        bottom: layout.action_bottom,
    };
    DrawTextW(mem, action.as_ptr(), -1, &mut ar, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);

    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);

    SelectObject(mem, old_font);
    DeleteObject(status_font);
    DeleteObject(action_font);
    SelectObject(mem, old_bmp);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i32;
            let mut need_paint = false;
            {
                let mut guard = PILL.lock().unwrap();
                if let Some(p) = guard.as_mut() {
                    if p.hwnd == hwnd {
                        let inside = x >= p.layout.action_left && x <= p.layout.action_right;
                        if inside != p.hover {
                            p.hover = inside;
                            need_paint = true;
                        }
                    }
                }
            }
            if need_paint {
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i32;
            let cb = {
                let guard = PILL.lock().unwrap();
                match guard.as_ref() {
                    Some(p)
                        if p.hwnd == hwnd
                            && x >= p.layout.action_left
                            && x <= p.layout.action_right
                            && y >= p.layout.action_top
                            && y <= p.layout.action_bottom =>
                    {
                        Some(p.on_action)
                    }
                    _ => None,
                }
            };
            if let Some(cb) = cb {
                cb();
            }
            0
        }
        WM_SETCURSOR => {
            // LOWORD(lparam) == HTCLIENT: pointer is over our client area.
            if (lparam as u32 & 0xFFFF) == HTCLIENT {
                let over_action = PILL.lock().unwrap().as_ref().map(|p| p.hover).unwrap_or(false);
                let cur = LoadCursorW(std::ptr::null_mut(), if over_action { IDC_HAND } else { IDC_ARROW });
                SetCursor(cur);
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
