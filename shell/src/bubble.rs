//! Native GDI child window for the AI action bubble ("Clicking element" / "Typing text").
//!
//! Shown next to the element an MCP tool is acting on, like ego's cursor caption. It is a
//! plain Win32 child of the main window (same reasoning as `pill.rs`: a CEF Views overlay
//! would swallow clicks for the whole window). `WM_NCHITTEST` answers `HTTRANSPARENT` and
//! the window has `WS_EX_TRANSPARENT`, so every mouse event falls through to the page — the
//! bubble never steals the pointer, never activates, and never blocks the user's mouse.
//!
//! 0.7.33: a second instance of the same bubble is created as a **top-level click-through
//! popup** (`show_hint` / `hide_hint`) for the input shield's cursor hint over the Agent task
//! window: the main-window child above cannot be positioned over another top-level window.
//!
//! 0.7.34: a third instance (`show_action` / `hide_action`, class `RmbAgentBubble`) is the
//! AI's **action bubble** over the Agent task window ("正在浏览网页" next to the AI pointer) —
//! the same top-level click-through popup, separate from the shield hint so the two can be
//! on screen at once (the action bubble steps aside when it would overlap the hint).
//!
//! UI-thread only (created from `on_window_created`, updated from posted tasks).

#![cfg(windows)]

use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateRoundRectRgn,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FillRgn,
    GetTextExtentPoint32W, GetDC, InvalidateRect, Polygon, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, SetWindowRgn, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FW_NORMAL, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetSystemMetrics, RegisterClassExW, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, HTTRANSPARENT, HWND_TOPMOST, HWND_TOP, LWA_ALPHA, SM_CXSCREEN,
    SM_CYSCREEN, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNA, WM_ERASEBKGND, WM_NCHITTEST,
    WM_PAINT, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CLASS_NAME: &str = "RmbAgentBubble";
/// Top-level popup variant used over the Agent task window (input shield cursor hint).
const HINT_CLASS_NAME: &str = "RmbAgentHint";
/// Top-level popup variant for the AI action bubble over the Agent task window (0.7.34).
const ACTION_CLASS_NAME: &str = "RmbAgentBubble";

// COLORREF = 0x00BBGGRR. Light is the ego-style white caption; dark flips it to a dark card
// so the caption does not glare over dark pages.
fn bubble_bg() -> u32 {
    if crate::ui_theme::is_dark() {
        0x0034_3130 // #303134
    } else {
        0x00FF_FFFF // #FFFFFF
    }
}
fn bubble_border() -> u32 {
    if crate::ui_theme::is_dark() {
        0x0068_635F // #5F6368
    } else {
        0x00E0_DCDA // #DADCE0
    }
}
fn bubble_text() -> u32 {
    if crate::ui_theme::is_dark() {
        0x00ED_EAE8 // #E8EAED
    } else {
        0x001F_1F1F // #1F1F1F
    }
}
fn bubble_arrow() -> u32 {
    if crate::ui_theme::is_dark() {
        0x00ED_EAE8 // #E8EAED
    } else {
        0x0024_2120 // #202124
    }
}

struct Bubble {
    hwnd: HWND,
    dpi: u32,
    visible: bool,
    label: String,
    layout: Layout,
    /// Last placed top-left (physical screen px) for the top-level popups; used to keep the
    /// action bubble clear of the shield hint.
    x: i32,
    y: i32,
}

#[derive(Clone, Copy, Default)]
struct Layout {
    /// DIP size (the window itself is positioned/sized in physical pixels by the caller's DIP
    /// coordinates scaled through `dpi`).
    w: i32,
    h: i32,
    arrow_x: i32,
    arrow_y: i32,
    text_x: i32,
    scale: f32,
}

// Only touched on the UI thread (Mutex for the thread-local-free static like `pill.rs`).
unsafe impl Send for Bubble {}

static BUBBLE: Mutex<Option<Bubble>> = Mutex::new(None);
/// 0.7.33: top-level click-through hint popup (input shield over the Agent task window).
static HINT: Mutex<Option<Bubble>> = Mutex::new(None);
/// 0.7.34: top-level click-through action bubble (AI pointer caption over the Agent window).
static ACTION: Mutex<Option<Bubble>> = Mutex::new(None);

/// Which of the three bubble windows a call addresses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// Child of the main window (the user's own page).
    Child,
    /// Top-level popup: input shield cursor hint.
    Hint,
    /// Top-level popup: AI action bubble over the Agent window.
    Action,
}

fn slot_mutex(slot: Slot) -> &'static Mutex<Option<Bubble>> {
    match slot {
        Slot::Child => &BUBBLE,
        Slot::Hint => &HINT,
        Slot::Action => &ACTION,
    }
}

fn slot_class(slot: Slot) -> &'static str {
    match slot {
        Slot::Child => CLASS_NAME,
        Slot::Hint => HINT_CLASS_NAME,
        Slot::Action => ACTION_CLASS_NAME,
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn register_class(class: &str) -> bool {
    unsafe {
        let name = wide(class);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: GetModuleHandleW(std::ptr::null()),
            lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    }
}

fn class_registered() -> bool {
    static REG: OnceLock<bool> = OnceLock::new();
    *REG.get_or_init(|| register_class(CLASS_NAME))
}

fn hint_class_registered() -> bool {
    static REG: OnceLock<bool> = OnceLock::new();
    *REG.get_or_init(|| register_class(HINT_CLASS_NAME))
}

fn action_class_registered() -> bool {
    static REG: OnceLock<bool> = OnceLock::new();
    *REG.get_or_init(|| register_class(ACTION_CLASS_NAME))
}

/// Create the (hidden) bubble as a child of `parent`.
pub fn init(parent: isize) {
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
            WS_CHILD | WS_CLIPSIBLINGS,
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
        *BUBBLE.lock().unwrap() = Some(Bubble {
            hwnd,
            dpi,
            visible: false,
            label: String::new(),
            layout: Layout::default(),
            x: 0,
            y: 0,
        });
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

fn measure_widths(font_px: i32, text: &str) -> (i32, i32) {
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        let font = make_font(font_px, FW_NORMAL as i32);
        let old = SelectObject(hdc, font);
        let mut sz = SIZE::default();
        let s = wide(text);
        // Explicit length: cch = -1 fails with ERROR_INVALID_PARAMETER (measured width 0).
        GetTextExtentPoint32W(hdc, s.as_ptr(), (s.len() - 1) as i32, &mut sz);
        SelectObject(hdc, old);
        DeleteObject(font);
        ReleaseDC(std::ptr::null_mut(), hdc);
        (sz.cx, sz.cy)
    }
}

fn compute_layout(dpi: u32, label: &str) -> Layout {
    let scale = dpi as f32 / 96.0;
    let font_px = -((12.5 * scale).round() as i32);
    let (tw, _th) = measure_widths(font_px, label);
    let pad_l = (8.0 * scale).round() as i32;
    let pad_r = (10.0 * scale).round() as i32;
    let arrow_w = (12.0 * scale).round() as i32;
    let gap = (6.0 * scale).round() as i32;
    let h = (26.0 * scale).round() as i32;
    let arrow_y = ((h - arrow_w) / 2).max(0);
    Layout {
        w: pad_l + arrow_w + gap + tw + pad_r,
        h,
        arrow_x: pad_l,
        arrow_y,
        text_x: pad_l + arrow_w + gap,
        scale,
    }
}

fn layout_for(label: &str) -> Layout {
    let dpi = BUBBLE.lock().unwrap().as_ref().map(|b| b.dpi).unwrap_or(96);
    compute_layout(dpi, label)
}

/// DIP size of the bubble for `label` (used by the caller to clamp it inside the page rect).
pub fn measure(label: &str) -> (i32, i32) {
    let l = layout_for(label);
    (l.w, l.h)
}

/// Show the bubble at DIP client coordinates `(x, y)` (top-left corner).
pub fn show(x: i32, y: i32, label: &str) {
    let (hwnd, layout) = {
        let mut guard = BUBBLE.lock().unwrap();
        let Some(b) = guard.as_mut() else {
            return;
        };
        if b.label != label || b.layout.w == 0 {
            b.layout = compute_layout(b.dpi, label);
            b.label = label.to_string();
        }
        b.visible = true;
        (b.hwnd, b.layout)
    };
    let s = layout.scale;
    let px = (x as f32 * s).round() as i32;
    let py = (y as f32 * s).round() as i32;
    let pw = layout.w;
    let ph = layout.h;
    unsafe {
        SetWindowPos(hwnd, HWND_TOP, px, py, pw, ph, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let r = (8.0 * s).round() as i32;
        let rgn = CreateRoundRectRgn(0, 0, pw + 1, ph + 1, r * 2, r * 2);
        if !rgn.is_null() {
            SetWindowRgn(hwnd, rgn, 1);
        }
        ShowWindow(hwnd, SW_SHOWNA);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

/// Hide the bubble (no-op when already hidden or not created).
pub fn hide() {
    let hwnd = {
        let mut guard = BUBBLE.lock().unwrap();
        match guard.as_mut() {
            Some(b) if b.visible => {
                b.visible = false;
                Some(b.hwnd)
            }
            _ => None,
        }
    };
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Lazily create a top-level click-through popup (no parent window, never activates, never
/// takes a click: layered + `WS_EX_TRANSPARENT` + `WM_NCHITTEST -> HTTRANSPARENT`).
fn ensure_popup(slot: Slot) -> bool {
    let m = slot_mutex(slot);
    if m.lock().unwrap().is_some() {
        return true;
    }
    let registered = match slot {
        Slot::Child => class_registered(),
        Slot::Hint => hint_class_registered(),
        Slot::Action => action_class_registered(),
    };
    if !registered {
        return false;
    }
    unsafe {
        let class = slot_class(slot);
        let name = wide(class);
        let title = wide("");
        let hinst = GetModuleHandleW(std::ptr::null());
        let mut layered = true;
        let mut hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            // Layered popups can fail on some sessions: fall back to a plain popup.
            layered = false;
            hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TRANSPARENT,
                name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
        }
        if hwnd.is_null() {
            return false;
        }
        if layered {
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
        }
        let mut dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            dpi = GetDpiForSystem();
        }
        if dpi == 0 {
            dpi = 96;
        }
        *m.lock().unwrap() = Some(Bubble {
            hwnd,
            dpi,
            visible: false,
            label: String::new(),
            layout: Layout::default(),
            x: 0,
            y: 0,
        });
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    true
}

/// Place a top-level popup at physical screen px `(x, y)` (top-left corner), keeping the
/// topmost z-order. `bounds` (physical screen rect of the page) clamps the bubble inside
/// that rect with a 6 px margin; without bounds it is clamped to the primary screen.
fn place_popup(slot: Slot, x: i32, y: i32, label: &str, bounds: Option<(i32, i32, i32, i32)>) {
    if !ensure_popup(slot) {
        return;
    }
    let m = slot_mutex(slot);
    let (hwnd, layout) = {
        let mut guard = m.lock().unwrap();
        let Some(b) = guard.as_mut() else {
            return;
        };
        if b.label != label || b.layout.w == 0 {
            b.layout = compute_layout(b.dpi, label);
            b.label = label.to_string();
        }
        b.visible = true;
        (b.hwnd, b.layout)
    };
    let (px, py) = match bounds {
        Some((bx, by, bw, bh)) => {
            let mut px = x;
            let mut py = y;
            if px + layout.w > bx + bw - 6 {
                px = bx + bw - layout.w - 6;
            }
            if py + layout.h > by + bh - 6 {
                py = by + bh - layout.h - 6;
            }
            if px < bx + 6 {
                px = bx + 6;
            }
            if py < by + 6 {
                py = by + 6;
            }
            (px, py)
        }
        None => {
            let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
            let mut px = x;
            let mut py = y;
            if sw > 0 && px + layout.w > sw - 4 {
                px = (sw - layout.w - 4).max(4);
            }
            if sh > 0 && py + layout.h > sh - 4 {
                py = (sh - layout.h - 4).max(4);
            }
            (px, py)
        }
    };
    if let Some(b) = m.lock().unwrap().as_mut() {
        b.x = px;
        b.y = py;
    }
    unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            px,
            py,
            layout.w,
            layout.h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let r = (8.0 * layout.scale).round() as i32;
        let rgn = CreateRoundRectRgn(0, 0, layout.w + 1, layout.h + 1, r * 2, r * 2);
        if !rgn.is_null() {
            SetWindowRgn(hwnd, rgn, 1);
        }
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

/// Hide one popup slot (no-op when already hidden or not created).
fn hide_slot(slot: Slot) {
    let hwnd = {
        let mut guard = slot_mutex(slot).lock().unwrap();
        match guard.as_mut() {
            Some(b) if b.visible => {
                b.visible = false;
                Some(b.hwnd)
            }
            _ => None,
        }
    };
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Show the top-level hint popup at physical **screen** pixels `(x, y)` (top-left corner),
/// clamped to the primary screen so it never drifts off the right/bottom edge. Used by the
/// input shield over the Agent task window (the main-window child bubble cannot go there).
pub fn show_hint(x: i32, y: i32, label: &str) {
    place_popup(Slot::Hint, x, y, label, None);
}

/// Hide the top-level hint popup (no-op when already hidden or not created).
pub fn hide_hint() {
    hide_slot(Slot::Hint);
}

/// Physical-pixel size of the action bubble for `label` (measured at the popup's DPI).
pub fn measure_px(label: &str) -> (i32, i32) {
    ensure_popup(Slot::Action);
    let dpi = ACTION.lock().unwrap().as_ref().map(|b| b.dpi).unwrap_or(96);
    let l = compute_layout(dpi, label);
    (l.w, l.h)
}

/// 0.7.34: show the AI action bubble at physical **screen** pixels `(x, y)` over the Agent
/// task window (its own top-level click-through popup, so it coexists with the 0.7.33 shield
/// hint: when the two would overlap, the bubble steps below — or above — the hint).
pub fn show_action(x: i32, y: i32, label: &str, bounds: Option<(i32, i32, i32, i32)>) {
    ensure_popup(Slot::Action);
    let (w, h) = measure_px(label);
    let px = x;
    let mut py = y;
    let hint = {
        let guard = HINT.lock().unwrap();
        match guard.as_ref() {
            Some(b) if b.visible && b.layout.w > 0 => Some((b.x, b.y, b.layout.w, b.layout.h)),
            _ => None,
        }
    };
    if let Some((hx, hy, hw, hh)) = hint {
        let overlap = px < hx + hw && hx < px + w && py < hy + hh && hy < py + h;
        if overlap {
            let down = hy + hh + 8;
            let up = hy - h - 8;
            let fits_down = match bounds {
                Some((_, by, _, bh)) => down + h <= by + bh - 6,
                None => true,
            };
            py = if fits_down { down } else { up };
        }
    }
    place_popup(Slot::Action, px, py, label, bounds);
}

/// Hide the AI action bubble (no-op when already hidden or not created).
pub fn hide_action() {
    hide_slot(Slot::Action);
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

/// Layout + label of whichever bubble window (main-window child, shield hint or action
/// bubble) is `hwnd`.
fn state_for(hwnd: HWND) -> Option<(Layout, String)> {
    for slot in [Slot::Child, Slot::Hint, Slot::Action] {
        let guard = slot_mutex(slot).lock().unwrap();
        if let Some(b) = guard.as_ref() {
            if b.hwnd == hwnd {
                return Some((b.layout, b.label.clone()));
            }
        }
    }
    None
}

unsafe fn paint(hwnd: HWND) {
    let snap = state_for(hwnd);
    let Some((layout, label)) = snap else {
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
    let scale = layout.scale;

    // 1px border: fill the whole client with the border colour, then the inset rounded rect
    // with the background colour.
    let full = RECT { left: 0, top: 0, right: w, bottom: h };
    let border = CreateSolidBrush(bubble_border());
    FillRect(mem, &full, border);
    DeleteObject(border);
    let bg = CreateSolidBrush(bubble_bg());
    let r = ((8.0 * scale).round() as i32 - 1).max(1);
    let inner = CreateRoundRectRgn(1, 1, w - 1, h - 1, r * 2, r * 2);
    if !inner.is_null() {
        FillRgn(mem, inner, bg);
        DeleteObject(inner);
    }
    DeleteObject(bg);
    SetBkMode(mem, TRANSPARENT as i32);

    // Cursor arrow (classic pointer shape) on the left, scaled to the DPI.
    let pts: [(f32, f32); 7] = [
        (0.0, 0.0),
        (0.0, 10.4),
        (2.5, 8.0),
        (4.3, 11.6),
        (6.0, 10.8),
        (4.3, 7.3),
        (7.5, 7.0),
    ];
    let poly: Vec<POINT> = pts
        .iter()
        .map(|(px, py)| POINT {
            x: layout.arrow_x + (px * scale).round() as i32,
            y: layout.arrow_y + (py * scale).round() as i32,
        })
        .collect();
    let arrow = CreateSolidBrush(bubble_arrow());
    let old_brush = SelectObject(mem, arrow);
    Polygon(mem, poly.as_ptr(), poly.len() as i32);
    SelectObject(mem, old_brush);
    DeleteObject(arrow);

    let font_px = -((12.5 * scale).round() as i32);
    let font = make_font(font_px, FW_NORMAL as i32);
    let old_font = SelectObject(mem, font);
    SetTextColor(mem, bubble_text());
    let mut tr = RECT {
        left: layout.text_x,
        top: 0,
        right: w,
        bottom: h,
    };
    let text = wide(&label);
    DrawTextW(
        mem,
        text.as_ptr(),
        -1,
        &mut tr,
        DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX,
    );

    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);

    SelectObject(mem, old_font);
    DeleteObject(font);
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
        // Let every mouse event fall through to the page underneath.
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
