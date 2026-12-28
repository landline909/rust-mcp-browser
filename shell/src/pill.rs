#![allow(dead_code)]
//! Native GDI child window for the AI task bar (bottom-centre of the Agent task window).
//!
//! Why not a CEF Views overlay (`Window::add_overlay_view`)? That overlay swallows mouse
//! input for the whole window's Views layer: the address bar, toolbar buttons and bookmark
//! chips stop reacting to clicks (even while the overlay is hidden and even with
//! `can_activate = 0`). A plain Win32 child window only owns its own small rectangle, so
//! the rest of the browser keeps working.
//!
//! Layout (ego-style, dark rounded bar):
//!   [✦]  Agent 任务              │  接管   终止任务
//!        Agent 正在控制
//! States (ego-aligned):
//!   Busy      正在跑任务：Agent 正在控制 + 旋转蓝色进度环 + [接管][终止任务]
//!   Taken     用户点了接管：你正在控制 + 静止灰环 + [交还给 Agent][终止任务]
//!   Stopped   用户点了终止：任务已终止 + 静止红环 + [恢复 AI][结束任务]
//!   Completed 任务刚结束：任务已完成 + 绿星，2.5s 后自动收起（无按钮）
//!   NeedsUser 0.7.34: Agent 交回给用户：需要你处理 + 琥珀环 + [接管][终止任务]
//! The bar stays up for the whole task (driven by `task_active`, not the 10s activity lease);
//! the lease only flips the spinner between fast/slow (`anim_fast`).
//!
//! Visual language (0.7.24, ego's dark pill with a tech finish, pure GDI so no extra deps):
//!   - bar: vertical gradient + 1px cool border, pill window region
//!   - icon: soft outer glow + gradient disc with a 1px rim, rotating 3-dot comet, 4-point star
//!   - buttons: filled pill capsules — neutral (接管), blue accent (交还 / 恢复 AI),
//!     dark red-outline (终止任务) — each with a brighter hover state; the rects never move.
//!
//! 0.7.28–0.7.33 this bar was only used by the (removed) main-window task bar and the Agent
//! window carried a CEF Views strip instead; 0.7.34 docks this native pill back onto the
//! Agent task window (`init(agent_hwnd, ..)` from the window's `on_window_created`).
//!
//! UI-thread only (created from `on_window_created`, repainted by `update` on the UI thread
//! and by the window procedure).

/// Visual state of the task bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PillMode {
    /// AI is driving the browser: [接管] [终止任务].
    Busy = 0,
    /// User clicked 接管: [交还给 Agent] [终止任务].
    Taken = 1,
    /// User clicked 终止任务: [恢复 AI] [结束任务].
    Stopped = 2,
    /// Task just ended: a 2.5s "任务已完成" flash with no buttons.
    Completed = 3,
    /// 0.7.34: the AI handed a manual step to the user: [接管] [终止任务], amber.
    NeedsUser = 4,
}

/// Which button the user clicked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PillAction {
    /// 接管 / 交还 AI / 恢复 AI
    Primary,
    /// 终止任务
    Stop,
    /// 结束任务（终止态下的「结束任务」出口：关掉任务条并清掉任务状态，标签与空间保留）
    Dismiss,
}

pub const TITLE_BUSY: &str = "Agent 任务";
pub const STATUS_BUSY: &str = "Agent 正在控制";
pub const STATUS_TAKEN: &str = "你正在控制";
pub const STATUS_STOPPED: &str = "任务已终止";
pub const STATUS_COMPLETED: &str = "任务已完成";
pub const STATUS_NEEDS_USER: &str = "需要你处理";
/// 0.7.33/0.7.34: status line flashed for ~1.6 s after the input shield swallowed a click on
/// the locked page. The single source of this text: `compute_layout` reserves its width in
/// Busy so the bar does not jump while the hint is up.
pub const STATUS_SHIELD_HINT: &str = "Agent 正在控制 · 点「接管」解锁";
const ACTION_HANDOFF: &str = "接管";
const ACTION_RESUME_AI: &str = "交还给 Agent";
const ACTION_RESTORE: &str = "恢复 AI";
const ACTION_STOP: &str = "终止任务";
const ACTION_DISMISS: &str = "结束任务";

/// Label of the primary button for a mode (pure; unit-tested on every platform).
pub fn primary_label(mode: PillMode) -> &'static str {
    match mode {
        PillMode::Busy => ACTION_HANDOFF,
        PillMode::Taken => ACTION_RESUME_AI,
        PillMode::Stopped => ACTION_RESTORE,
        PillMode::Completed => "",
        PillMode::NeedsUser => ACTION_HANDOFF,
    }
}

/// Status line colour token of a mode (pure; `u32` is a COLORREF, 0x00BBGGRR).
pub fn status_color(mode: PillMode) -> u32 {
    match mode {
        PillMode::Busy => rgb(138, 180, 248),    // #8AB4F8
        PillMode::Taken => rgb(160, 168, 178),   // #A0A8B2
        PillMode::Stopped => rgb(242, 139, 130), // #F28B82
        PillMode::Completed => rgb(129, 201, 149), // #81C995
        PillMode::NeedsUser => rgb(253, 214, 99), // #FDD663
    }
}

/// The primary capsule is the blue accent in Taken/Stopped, neutral otherwise.
pub fn primary_accent(mode: PillMode) -> bool {
    matches!(mode, PillMode::Taken | PillMode::Stopped)
}

// COLORREF = 0x00BBGGRR; `rgb()` keeps the channel order readable.
const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[cfg(not(windows))]
pub fn init(_parent: isize, _on_action: fn(PillAction)) {}
#[cfg(not(windows))]
pub fn detach(_parent: isize) {}
#[cfg(not(windows))]
pub fn parent_hwnd() -> isize {
    0
}
#[cfg(not(windows))]
pub fn screen_rect() -> Option<(i32, i32, i32, i32)> {
    None
}
#[cfg(not(windows))]
pub fn update(_visible: bool, _mode: PillMode, _title: &str, _status: &str) {}
#[cfg(not(windows))]
pub fn raise() {}
#[cfg(not(windows))]
pub fn refresh() {}
#[cfg(not(windows))]
pub fn dpi_scale() -> f32 {
    1.0
}
#[cfg(not(windows))]
pub fn client_size() -> Option<(i32, i32)> {
    None
}
#[cfg(not(windows))]
pub fn covered_by_sibling() -> bool {
    false
}
#[cfg(not(windows))]
pub fn debug_rects() -> Option<(i32, i32, i32, i32, i32, i32, i32, i32)> {
    None
}

#[cfg(windows)]
mod win {
use super::*;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateEllipticRgn, CreateFontW,
    CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse,
    EndPaint, FillRect, GetStockObject, GetTextExtentPoint32W, GetDC, GradientFill,
    InvalidateRect, Polygon, ReleaseDC, RestoreDC, RoundRect, SaveDC, SelectClipRgn, SelectObject,
    SetBkMode, SetTextColor, SetWindowRgn, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_CENTER, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, GRADIENT_FILL_RECT_V,
    GRADIENT_RECT, HDC, NULL_BRUSH, NULL_PEN, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
    TRIVERTEX,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetClientRect, GetWindow, KillTimer,
    LoadCursorW, RegisterClassExW, SetCursor, SetTimer, SetWindowPos, ShowWindow, GW_HWNDPREV,
    HTCLIENT, HWND_TOP, IDC_ARROW, IDC_HAND, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE,
    SW_SHOWNA, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_TIMER,
    WNDCLASSEXW,
};

/// Not generated by windows-sys; documented value of WM_MOUSELEAVE.
const WM_MOUSELEAVE: u32 = 0x02A3;

const CLASS_NAME: &str = "RmbControlPill";

/// Bar fill gradient (top, bottom). The bar is a dark capsule in both themes; the dark
/// theme lifts the top stop so it still separates from a dark page.
fn bar_grad() -> (u32, u32) {
    if crate::ui_theme::is_dark() {
        (rgb(45, 49, 58), rgb(19, 21, 26))
    } else {
        (rgb(50, 54, 63), rgb(22, 24, 30))
    }
}
fn bar_border() -> u32 {
    if crate::ui_theme::is_dark() {
        rgb(64, 74, 90)
    } else {
        rgb(72, 82, 98)
    }
}
fn icon_glow() -> u32 {
    rgb(46, 54, 70)
}
fn icon_grad() -> (u32, u32) {
    (rgb(80, 93, 114), rgb(37, 43, 57))
}
fn icon_border() -> u32 {
    rgb(104, 120, 146)
}
/// Button capsule palette for one state: (top, bottom, border).
fn primary_grad(hovered: bool, accent: bool) -> (u32, u32, u32) {
    match (accent, hovered) {
        (false, false) => (rgb(80, 87, 100), rgb(52, 58, 68), rgb(98, 106, 122)),
        (false, true) => (rgb(98, 106, 122), rgb(66, 74, 86), rgb(122, 132, 150)),
        (true, false) => (rgb(86, 150, 246), rgb(44, 104, 224), rgb(116, 172, 255)),
        (true, true) => (rgb(108, 168, 255), rgb(60, 122, 242), rgb(146, 192, 255)),
    }
}
fn stop_grad(hovered: bool) -> (u32, u32, u32) {
    if hovered {
        (rgb(86, 46, 56), rgb(58, 30, 38), rgb(152, 74, 88))
    } else {
        (rgb(64, 36, 44), rgb(42, 24, 30), rgb(112, 54, 66))
    }
}
const COLOR_ICON_FG: u32 = rgb(240, 244, 249); // #F0F4F9
const COLOR_TITLE: u32 = rgb(246, 248, 251); // #F6F8FB
const COLOR_ACTION: u32 = rgb(246, 248, 251); // #F6F8FB
const COLOR_ACTION_ACCENT: u32 = rgb(255, 255, 255); // #FFFFFF on the accent capsule
const COLOR_STOP: u32 = rgb(255, 138, 128); // #FF8A80
const COLOR_STATUS_BUSY: u32 = rgb(138, 180, 248); // #8AB4F8
const COLOR_ICON_TAKEN: u32 = rgb(160, 168, 178); // #A0A8B2
const COLOR_RING_DIM1: u32 = rgb(94, 134, 192); // #5E86C0
const COLOR_RING_DIM2: u32 = rgb(63, 90, 133); // #3F5A85
const COLOR_SEP: u32 = rgb(60, 68, 82); // #3C4452
/// Timer id for the busy spinner (WM_TIMER).
const ANIM_TIMER_ID: usize = 1;
/// Spinner frame interval (ms): 8 steps ≈ 640ms per turn.
const ANIM_INTERVAL_MS: u32 = 80;

struct Pill {
    parent: HWND,
    hwnd: HWND,
    dpi: u32,
    on_action: fn(PillAction),
    visible: bool,
    mode: PillMode,
    title: String,
    status: String,
    hover: u8, // 0 = none, 1 = primary, 2 = stop
    tracking: bool,
    /// Spinner frame 0..8 (advanced by WM_TIMER while Busy).
    anim_phase: u32,
    /// True while the WM_TIMER spinner is armed.
    timer_on: bool,
    layout: Layout,
    /// Last (x, y, w, h) the child window was placed at, so `update` can skip redundant
    /// `SetWindowPos` / region work when the parent did not move or resize.
    placed: Option<(i32, i32, i32, i32)>,
}

#[derive(Clone, Copy, Default)]
struct Layout {
    w: i32,
    h: i32,
    icon_cx: i32,
    icon_cy: i32,
    icon_r: i32,
    title_x: i32,
    title_top: i32,
    title_bottom: i32,
    status_top: i32,
    status_bottom: i32,
    sep_x: i32,
    primary_left: i32,
    primary_right: i32,
    stop_left: i32,
    stop_right: i32,
    btn_top: i32,
    btn_bottom: i32,
    show_stop: bool,
    /// Stopped: shows 「结束任务」 in the reserved secondary slot (dismisses the bar).
    show_dismiss: bool,
    /// False for Completed: the bar is a status flash, its button rects are inert.
    interactive: bool,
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

/// Create the (hidden) task bar as a child of `parent`. `on_action` runs on the UI thread when
/// the user clicks a button. Re-calling it re-binds the single pill to another parent window
/// (the Agent window is recreated for every new task Space); the previous child is destroyed
/// first so no stale HWND is ever left behind.
pub fn init(parent: isize, on_action: fn(PillAction)) {
    let parent = parent as HWND;
    if parent.is_null() || !class_registered() {
        return;
    }
    detach_all();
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
                mode: PillMode::Busy,
                title: TITLE_BUSY.to_string(),
                status: STATUS_BUSY.to_string(),
                hover: 0,
                tracking: false,
                anim_phase: 0,
                timer_on: false,
                layout: Layout::default(),
                placed: None,
            });
        }
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Destroy the current pill child (if any) and forget it. Used before re-binding in `init`.
fn detach_all() {
    let old = PILL.lock().unwrap().take();
    if let Some(p) = old {
        unsafe {
            if p.timer_on {
                KillTimer(p.hwnd, ANIM_TIMER_ID);
            }
            let _ = ShowWindow(p.hwnd, SW_HIDE);
            DestroyWindow(p.hwnd);
        }
    }
}

/// Unbind the pill when its parent window is being destroyed: hides and destroys the child
/// so the global state never points at a dead HWND (a later `init` binds the next Agent
/// window). No-op when the pill belongs to another window. UI thread only.
pub fn detach(parent: isize) {
    let parent = parent as HWND;
    if parent.is_null() {
        return;
    }
    let mine = PILL
        .lock()
        .unwrap()
        .as_ref()
        .map(|p| p.parent == parent)
        .unwrap_or(false);
    if mine {
        detach_all();
    }
}

/// HWND of the window the pill is currently a child of (0 = unbound). UI thread only.
pub fn parent_hwnd() -> isize {
    PILL.lock()
        .unwrap()
        .as_ref()
        .map(|p| p.parent as isize)
        .unwrap_or(0)
}

/// Screen rect (physical px) of the visible pill, or `None` while it is hidden. Used by the
/// window aura to cut the capsule out of its glow (the pill is a child of the Agent window,
/// so a top-level aura would otherwise tint it).
pub fn screen_rect() -> Option<(i32, i32, i32, i32)> {
    let hwnd = {
        let guard = PILL.lock().unwrap();
        match guard.as_ref() {
            Some(p) if p.visible => p.hwnd,
            _ => return None,
        }
    };
    let mut r = RECT::default();
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r) } == 0 {
        return None;
    }
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    Some((r.left, r.top, w, h))
}

/// Device pixel ratio of the pill's parent window (e.g. 1.5 at 150% scaling).
pub fn dpi_scale() -> f32 {
    PILL.lock()
        .unwrap()
        .as_ref()
        .map(|p| p.dpi as f32 / 96.0)
        .unwrap_or(1.0)
}

/// Parent client size, polled off-thread so the task bar can follow window resizes.
pub fn client_size() -> Option<(i32, i32)> {
    let parent = PILL.lock().unwrap().as_ref().map(|p| p.parent)?;
    let mut r = RECT::default();
    let ok = unsafe { GetClientRect(parent, &mut r) };
    if ok == 0 {
        return None;
    }
    Some((r.right - r.left, r.bottom - r.top))
}

/// Show/hide the task bar, update its texts and re-dock it bottom-centre. UI thread only.
pub fn update(visible: bool, mode: PillMode, title: &str, status: &str) {
    let (hwnd, parent, layout, arm_timer, disarm_timer, relayout, show_changed) = {
        let mut guard = PILL.lock().unwrap();
        let Some(p) = guard.as_mut() else {
            return;
        };
        let relayout = p.mode != mode || p.title != title || p.status != status || p.layout.w == 0;
        if relayout {
            p.layout = compute_layout(p.dpi, mode, title, status);
            p.mode = mode;
            p.title = title.to_string();
            p.status = status.to_string();
        }
        let show_changed = p.visible != visible;
        if show_changed {
            p.visible = visible;
            if !visible {
                p.hover = 0;
            }
        }
        let want_timer = visible && mode == PillMode::Busy;
        let arm_timer = want_timer && !p.timer_on;
        let disarm_timer = !want_timer && p.timer_on;
        if arm_timer {
            p.timer_on = true;
        }
        if disarm_timer {
            p.timer_on = false;
        }
        (p.hwnd, p.parent, p.layout, arm_timer, disarm_timer, relayout, show_changed)
    };
    unsafe {
        if arm_timer {
            SetTimer(hwnd, ANIM_TIMER_ID, ANIM_INTERVAL_MS, None);
        } else if disarm_timer {
            KillTimer(hwnd, ANIM_TIMER_ID);
        }
        let mut cr = RECT::default();
        GetClientRect(parent, &mut cr);
        let margin = (14.0 * layout.scale).round() as i32;
        let x = ((cr.right - layout.w) / 2).max(0);
        let y = (cr.bottom - layout.h - margin).max(0);
        let geo = (x, y, layout.w, layout.h);
        let moved = {
            let mut guard = PILL.lock().unwrap();
            match guard.as_mut() {
                Some(p) if p.hwnd == hwnd => {
                    if p.placed == Some(geo) && !relayout && !show_changed {
                        false
                    } else {
                        p.placed = Some(geo);
                        true
                    }
                }
                _ => true,
            }
        };
        if moved {
            // Raise above CEF's render widget window: it is created after us and otherwise
            // sits on top in the sibling z-order, swallowing clicks aimed at our buttons.
            SetWindowPos(hwnd, HWND_TOP, x, y, layout.w, layout.h, SWP_NOACTIVATE);
            let radius = (14.0 * layout.scale).round() as i32;
            let rgn = CreateRoundRectRgn(0, 0, layout.w + 1, layout.h + 1, radius * 2, radius * 2);
            if !rgn.is_null() {
                SetWindowRgn(hwnd, rgn, 1);
            }
            ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE });
        }
        if visible && (moved || relayout || show_changed) {
            InvalidateRect(hwnd, std::ptr::null(), 0);
        }
    }
}

/// Force a repaint of the visible pill (theme change: the palette is read at paint time).
pub fn refresh() {
    let hwnd = {
        let guard = PILL.lock().unwrap();
        match guard.as_ref() {
            Some(p) if p.visible => p.hwnd,
            _ => return,
        }
    };
    unsafe {
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

/// Bring the visible bar back to the top of the sibling z-order (called after another
/// native overlay — e.g. the input shield — was raised above the page).
pub fn raise() {
    let hwnd = {
        let guard = PILL.lock().unwrap();
        match guard.as_ref() {
            Some(p) if p.visible => p.hwnd,
            _ => return,
        }
    };
    unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
}

/// True when another sibling window (e.g. CEF's render widget, which Chromium creates after us
/// and may re-raise on navigation) sits above the visible task bar in z-order and would swallow
/// clicks aimed at our buttons. Our own action bubble is ignored (it is click-through).
pub fn covered_by_sibling() -> bool {
    let hwnd = {
        let guard = PILL.lock().unwrap();
        match guard.as_ref() {
            Some(p) if p.visible => p.hwnd,
            _ => return false,
        }
    };
    unsafe {
        let mut h = GetWindow(hwnd, GW_HWNDPREV);
        while !h.is_null() {
            let mut buf = [0u16; 64];
            let n = GetClassNameW(h, buf.as_mut_ptr(), 64).max(0) as usize;
            let cls = String::from_utf16_lossy(&buf[..n]);
            if cls != "RmbAgentBubble" && cls != "RmbControlShield" {
                return true;
            }
            h = GetWindow(h, GW_HWNDPREV);
        }
    }
    false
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

fn text_width(font_px: i32, weight: i32, text: &str) -> i32 {
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        let font = make_font(font_px, weight);
        let old = SelectObject(hdc, font);
        let mut sz = SIZE::default();
        let s = wide(text);
        // Explicit length (excluding the NUL): GetTextExtentPoint32W rejects cch = -1 with
        // ERROR_INVALID_PARAMETER, which used to measure every label as 0 wide.
        GetTextExtentPoint32W(hdc, s.as_ptr(), (s.len() - 1) as i32, &mut sz);
        SelectObject(hdc, old);
        DeleteObject(font);
        ReleaseDC(std::ptr::null_mut(), hdc);
        sz.cx
    }
}

/// Width of the primary button: the widest of all primary labels so the bar never changes
/// width (and its buttons never shift under the cursor) when the state flips.
fn primary_button_text_width(btn_px: i32) -> i32 {
    [ACTION_HANDOFF, ACTION_RESUME_AI, ACTION_RESTORE]
        .iter()
        .map(|l| text_width(btn_px, FW_NORMAL as i32, l))
        .max()
        .unwrap_or(0)
}

fn compute_layout(dpi: u32, mode: PillMode, title: &str, status: &str) -> Layout {
    let scale = dpi as f32 / 96.0;
    let title_px = -((13.0 * scale).round() as i32);
    let status_px = -((11.0 * scale).round() as i32);
    let btn_px = -((13.0 * scale).round() as i32);

    let h = (52.0 * scale).round() as i32;
    let pad_l = (10.0 * scale).round() as i32;
    let icon_d = (30.0 * scale).round() as i32;
    let text_x = pad_l + icon_d + (10.0 * scale).round() as i32;

    let title_w = text_width(title_px, FW_SEMIBOLD as i32, title);
    let status_w = text_width(status_px, FW_NORMAL as i32, status);
    // 0.7.34: Busy reserves the width of the blocked-click hint so the status flash
    // (`STATUS_SHIELD_HINT`) never makes the bar jump left/right under the cursor.
    let hint_w = if mode == PillMode::Busy {
        text_width(status_px, FW_NORMAL as i32, STATUS_SHIELD_HINT)
    } else {
        0
    };
    let text_w = title_w.max(status_w).max(hint_w);

    let sep_x = text_x + text_w + (12.0 * scale).round() as i32;

    let btn_h = (30.0 * scale).round() as i32;
    let btn_top = (h - btn_h) / 2;
    let btn_bottom = btn_top + btn_h;
    let btn_pad = (14.0 * scale).round() as i32;

    // Busy / Taken / NeedsUser show [primary][终止任务]; Stopped shows [恢复 AI][结束任务];
    // Completed shows no buttons. The rects (and so the bar width) are always reserved, so
    // the bar does not jump when the state flips or the status text changes length.
    let interactive = mode != PillMode::Completed;
    let show_stop = matches!(mode, PillMode::Busy | PillMode::Taken | PillMode::NeedsUser);
    let show_dismiss = mode == PillMode::Stopped;
    let primary_left = sep_x + (12.0 * scale).round() as i32;
    let primary_right = primary_left + primary_button_text_width(btn_px) + 2 * btn_pad;
    let l = primary_right + (8.0 * scale).round() as i32;
    let stop_right = l + text_width(btn_px, FW_NORMAL as i32, ACTION_STOP) + 2 * btn_pad;
    let (stop_left, stop_right) = (l, stop_right);
    let right_edge = stop_right;
    let w = right_edge + (10.0 * scale).round() as i32;

    Layout {
        w,
        h,
        icon_cx: pad_l + icon_d / 2,
        icon_cy: h / 2,
        icon_r: icon_d / 2,
        title_x: text_x,
        title_top: (9.0 * scale).round() as i32,
        title_bottom: (29.0 * scale).round() as i32,
        status_top: (29.0 * scale).round() as i32,
        status_bottom: (44.0 * scale).round() as i32,
        sep_x,
        primary_left,
        primary_right,
        stop_left,
        stop_right,
        btn_top,
        btn_bottom,
        show_stop,
        show_dismiss,
        interactive,
        scale,
    }
}

fn tv(x: i32, y: i32, color: u32) -> TRIVERTEX {
    TRIVERTEX {
        x,
        y,
        Red: ((color & 0xFF) as u16) << 8,
        Green: (((color >> 8) & 0xFF) as u16) << 8,
        Blue: (((color >> 16) & 0xFF) as u16) << 8,
        Alpha: 0,
    }
}

/// Vertical two-stop gradient over a rectangle (clipped by the caller's DC clip).
unsafe fn fill_vgrad(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32, c_top: u32, c_bottom: u32) {
    let verts = [tv(left, top, c_top), tv(right, bottom, c_bottom)];
    let rect = GRADIENT_RECT { UpperLeft: 0, LowerRight: 1 };
    GradientFill(
        hdc,
        verts.as_ptr(),
        2,
        &rect as *const GRADIENT_RECT as *const core::ffi::c_void,
        1,
        GRADIENT_FILL_RECT_V,
    );
}

/// Filled pill (rounded rect, radius = half height gives a capsule) with a gradient.
unsafe fn fill_pill_grad(
    hdc: HDC,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    c_top: u32,
    c_bottom: u32,
) {
    let rgn = CreateRoundRectRgn(left, top, right + 1, bottom + 1, radius * 2, radius * 2);
    if rgn.is_null() {
        return;
    }
    let saved = SaveDC(hdc);
    SelectClipRgn(hdc, rgn);
    fill_vgrad(hdc, left, top, right + 1, bottom + 1, c_top, c_bottom);
    RestoreDC(hdc, saved);
    DeleteObject(rgn);
}

/// 1px rounded-rect outline.
unsafe fn stroke_pill(hdc: HDC, left: i32, top: i32, right: i32, bottom: i32, radius: i32, color: u32) {
    let saved = SaveDC(hdc);
    let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
    let pen = CreatePen(PS_SOLID, 1, color);
    let old_pen = SelectObject(hdc, pen);
    RoundRect(hdc, left, top, right + 1, bottom + 1, radius * 2, radius * 2);
    SelectObject(hdc, old_pen);
    SelectObject(hdc, old_brush);
    RestoreDC(hdc, saved);
    DeleteObject(pen);
}

/// Filled ellipse with a vertical gradient.
unsafe fn fill_ellipse_vgrad(hdc: HDC, cx: i32, cy: i32, rx: i32, ry: i32, c_top: u32, c_bottom: u32) {
    let rgn = CreateEllipticRgn(cx - rx, cy - ry, cx + rx + 1, cy + ry + 1);
    if rgn.is_null() {
        return;
    }
    let saved = SaveDC(hdc);
    SelectClipRgn(hdc, rgn);
    fill_vgrad(hdc, cx - rx, cy - ry, cx + rx + 1, cy + ry + 1, c_top, c_bottom);
    RestoreDC(hdc, saved);
    DeleteObject(rgn);
}

/// 1px ellipse outline.
unsafe fn stroke_ellipse(hdc: HDC, cx: i32, cy: i32, rx: i32, ry: i32, color: u32) {
    let saved = SaveDC(hdc);
    let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
    let pen = CreatePen(PS_SOLID, 1, color);
    let old_pen = SelectObject(hdc, pen);
    Ellipse(hdc, cx - rx, cy - ry, cx + rx + 1, cy + ry + 1);
    SelectObject(hdc, old_pen);
    SelectObject(hdc, old_brush);
    RestoreDC(hdc, saved);
    DeleteObject(pen);
}

unsafe fn paint(hwnd: HWND) {
    let snap = {
        let guard = PILL.lock().unwrap();
        match guard.as_ref() {
            Some(p) if p.hwnd == hwnd => {
                Some((p.layout, p.hover, p.mode, p.title.clone(), p.status.clone(), p.anim_phase))
            }
            _ => None,
        }
    };
    let Some((layout, hover, mode, title, status, anim_phase)) = snap else {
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
    // No outline pen: every shape below is a flat fill (the default 1px black pen would
    // draw a box around the sparkle / dots / disc).
    let old_pen = SelectObject(mem, GetStockObject(NULL_PEN));

    let scale = layout.scale;

    // Bar: vertical gradient capsule + 1px cool border (the window region rounds the corners).
    let (bar_top, bar_bottom) = bar_grad();
    fill_vgrad(mem, 0, 0, w, h, bar_top, bar_bottom);
    let bar_radius = (14.0 * scale).round() as i32;
    stroke_pill(mem, 0, 0, w - 1, h - 1, bar_radius, bar_border());
    SetBkMode(mem, TRANSPARENT as i32);

    // Icon: soft outer glow + gradient disc with a 1px rim.
    fill_ellipse_vgrad(
        mem,
        layout.icon_cx,
        layout.icon_cy,
        layout.icon_r + (2.0 * scale).round() as i32,
        layout.icon_r + (2.0 * scale).round() as i32,
        icon_glow(),
        icon_glow(),
    );
    let (icon_top, icon_bottom) = icon_grad();
    fill_ellipse_vgrad(
        mem,
        layout.icon_cx,
        layout.icon_cy,
        layout.icon_r,
        layout.icon_r,
        icon_top,
        icon_bottom,
    );
    stroke_ellipse(
        mem,
        layout.icon_cx,
        layout.icon_cy,
        layout.icon_r,
        layout.icon_r,
        icon_border(),
    );
    // Icon overlay: state ring + 4-point sparkle.
    {
        // State ring: 8 dots on a circle inside the disc. Busy is a rotating 3-dot comet
        // (one step per WM_TIMER tick, see ANIM_INTERVAL_MS); Taken/Stopped/NeedsUser are a
        // static grey/red/amber ring; Completed shows no ring.
        if mode != PillMode::Completed {
            let ring_r = layout.icon_r as f64 * 0.74;
            let dot = ((1.55 * scale).round() as i32).max(1);
            for k in 0..8 {
                let (draw, color) = match mode {
                    PillMode::Busy => {
                        let dist = (k + 8 - (anim_phase % 8)) % 8;
                        match dist {
                            0 => (true, COLOR_STATUS_BUSY),
                            1 => (true, COLOR_RING_DIM1),
                            2 => (true, COLOR_RING_DIM2),
                            _ => (false, 0),
                        }
                    }
                    PillMode::Taken => (true, COLOR_ICON_TAKEN),
                    PillMode::NeedsUser => (true, status_color(PillMode::NeedsUser)),
                    _ => (true, status_color(PillMode::Stopped)),
                };
                if !draw {
                    continue;
                }
                let ang = std::f64::consts::FRAC_PI_4 * k as f64 - std::f64::consts::FRAC_PI_2;
                let cx = layout.icon_cx + (ang.cos() * ring_r).round() as i32;
                let cy = layout.icon_cy + (ang.sin() * ring_r).round() as i32;
                let b = CreateSolidBrush(color);
                let old = SelectObject(mem, b);
                Ellipse(mem, cx - dot, cy - dot, cx + dot, cy + dot);
                SelectObject(mem, old);
                DeleteObject(b);
            }
        }

        // Sparkle (slightly smaller while the ring is shown so the two do not touch).
        let ro = (if mode == PillMode::Completed { 7.3 } else { 6.3 }) * scale;
        let ri = (if mode == PillMode::Completed { 3.0 } else { 2.6 }) * scale;
        let mut poly: Vec<POINT> = Vec::with_capacity(8);
        for k in 0..8 {
            let ang = std::f64::consts::FRAC_PI_4 * k as f64 - std::f64::consts::FRAC_PI_2;
            let rad = if k % 2 == 0 { ro } else { ri };
            poly.push(POINT {
                x: layout.icon_cx + (ang.cos() * rad as f64).round() as i32,
                y: layout.icon_cy + (ang.sin() * rad as f64).round() as i32,
            });
        }
        let star_color = match mode {
            PillMode::Busy => COLOR_ICON_FG,
            PillMode::Completed | PillMode::NeedsUser => status_color(mode),
            PillMode::Taken | PillMode::Stopped => COLOR_ICON_TAKEN,
        };
        let star = CreateSolidBrush(star_color);
        let old = SelectObject(mem, star);
        Polygon(mem, poly.as_ptr(), poly.len() as i32);
        SelectObject(mem, old);
        DeleteObject(star);
    }

    // Title + status.
    let title_px = -((13.0 * scale).round() as i32);
    let status_px = -((11.0 * scale).round() as i32);
    let btn_px = -((13.0 * scale).round() as i32);

    let title_font = make_font(title_px, FW_SEMIBOLD as i32);
    let old_font = SelectObject(mem, title_font);
    SetTextColor(mem, COLOR_TITLE);
    let mut tr = RECT {
        left: layout.title_x,
        top: layout.title_top,
        right: layout.sep_x,
        bottom: layout.title_bottom,
    };
    let tw = wide(&title);
    DrawTextW(mem, tw.as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX);

    let status_font = make_font(status_px, FW_NORMAL as i32);
    SelectObject(mem, status_font);
    SetTextColor(mem, status_color(mode));
    let mut sr = RECT {
        left: layout.title_x,
        top: layout.status_top,
        right: layout.sep_x,
        bottom: layout.status_bottom,
    };
    let sw = wide(&status);
    DrawTextW(mem, sw.as_ptr(), -1, &mut sr, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX);

    // Separator + buttons (Completed is a status flash only: no divider, no buttons).
    if layout.interactive {
        let sep = RECT {
            left: layout.sep_x,
            top: layout.btn_top + (4.0 * scale).round() as i32,
            right: layout.sep_x + 1,
            bottom: layout.btn_bottom - (4.0 * scale).round() as i32,
        };
        let sep_brush = CreateSolidBrush(COLOR_SEP);
        FillRect(mem, &sep, sep_brush);
        DeleteObject(sep_brush);

        let btn_radius = ((layout.btn_bottom - layout.btn_top) / 2).max(1);
        // Primary capsule: neutral for 接管, blue accent for 交还给 Agent / 恢复 AI.
        let accent = primary_accent(mode);
        let (pt, pb, pborder) = primary_grad(hover == 1, accent);
        fill_pill_grad(
            mem,
            layout.primary_left,
            layout.btn_top,
            layout.primary_right,
            layout.btn_bottom,
            btn_radius,
            pt,
            pb,
        );
        stroke_pill(
            mem,
            layout.primary_left,
            layout.btn_top,
            layout.primary_right,
            layout.btn_bottom,
            btn_radius,
            pborder,
        );
        if layout.show_stop || layout.show_dismiss {
            let (st, sb, sborder) = if layout.show_stop {
                stop_grad(hover == 2)
            } else {
                primary_grad(hover == 2, false)
            };
            fill_pill_grad(
                mem,
                layout.stop_left,
                layout.btn_top,
                layout.stop_right,
                layout.btn_bottom,
                btn_radius,
                st,
                sb,
            );
            stroke_pill(
                mem,
                layout.stop_left,
                layout.btn_top,
                layout.stop_right,
                layout.btn_bottom,
                btn_radius,
                sborder,
            );
        }

        let btn_font = make_font(btn_px, FW_SEMIBOLD as i32);
        SelectObject(mem, btn_font);
        SetTextColor(
            mem,
            if accent { COLOR_ACTION_ACCENT } else { COLOR_ACTION },
        );
        let mut pr = RECT {
            left: layout.primary_left,
            top: layout.btn_top,
            right: layout.primary_right,
            bottom: layout.btn_bottom,
        };
        let pw = wide(primary_label(mode));
        DrawTextW(mem, pw.as_ptr(), -1, &mut pr, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);

        if layout.show_stop || layout.show_dismiss {
            SetTextColor(mem, if layout.show_stop { COLOR_STOP } else { COLOR_ACTION });
            let mut stop_rect = RECT {
                left: layout.stop_left,
                top: layout.btn_top,
                right: layout.stop_right,
                bottom: layout.btn_bottom,
            };
            let stw = wide(if layout.show_stop { ACTION_STOP } else { ACTION_DISMISS });
            DrawTextW(
                mem,
                stw.as_ptr(),
                -1,
                &mut stop_rect,
                DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
            );
        }
        DeleteObject(btn_font);
    }

    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);

    SelectObject(mem, old_font);
    SelectObject(mem, old_pen);
    DeleteObject(title_font);
    DeleteObject(status_font);
    SelectObject(mem, old_bmp);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

/// Debug helper for the isolated UI probe (`RMB_DEBUG_UI=1`): button rects in pill client
/// pixels — (primary_left, primary_right, stop_left, stop_right, btn_top, btn_bottom, w, h).
pub fn debug_rects() -> Option<(i32, i32, i32, i32, i32, i32, i32, i32)> {
    let guard = PILL.lock().unwrap();
    let p = guard.as_ref()?;
    let l = &p.layout;
    Some((
        l.primary_left,
        l.primary_right,
        l.stop_left,
        l.stop_right,
        l.btn_top,
        l.btn_bottom,
        l.w,
        l.h,
    ))
}

/// Which button is under client point `(x, y)`: 0 none, 1 primary, 2 stop.
fn hit_button(layout: &Layout, x: i32, y: i32) -> u8 {
    if !layout.interactive {
        return 0;
    }
    if y < layout.btn_top || y > layout.btn_bottom {
        return 0;
    }
    if x >= layout.primary_left && x <= layout.primary_right {
        return 1;
    }
    if (layout.show_stop || layout.show_dismiss) && x >= layout.stop_left && x <= layout.stop_right {
        return 2;
    }
    0
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_TIMER => {
            if wparam == ANIM_TIMER_ID {
                let mut repaint = false;
                {
                    let mut guard = PILL.lock().unwrap();
                    if let Some(p) = guard.as_mut() {
                        if p.hwnd == hwnd && p.visible && p.mode == PillMode::Busy {
                            p.anim_phase = p.anim_phase.wrapping_add(1) % 8;
                            repaint = true;
                        }
                    }
                }
                if repaint {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i32;
            let mut need_paint = false;
            {
                let mut guard = PILL.lock().unwrap();
                if let Some(p) = guard.as_mut() {
                    if p.hwnd == hwnd {
                        if !p.tracking {
                            let mut tme = TRACKMOUSEEVENT {
                                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: hwnd,
                                dwHoverTime: 0,
                            };
                            TrackMouseEvent(&mut tme);
                            p.tracking = true;
                        }
                        let hit = hit_button(&p.layout, x, y);
                        if hit != p.hover {
                            p.hover = hit;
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
        WM_MOUSELEAVE => {
            let mut need_paint = false;
            {
                let mut guard = PILL.lock().unwrap();
                if let Some(p) = guard.as_mut() {
                    if p.hwnd == hwnd {
                        p.tracking = false;
                        if p.hover != 0 {
                            p.hover = 0;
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
                    Some(p) if p.hwnd == hwnd => match hit_button(&p.layout, x, y) {
                        1 => Some((p.on_action, PillAction::Primary)),
                        2 => Some((
                            p.on_action,
                            if p.mode == PillMode::Stopped {
                                PillAction::Dismiss
                            } else {
                                PillAction::Stop
                            },
                        )),
                        _ => None,
                    },
                    _ => None,
                }
            };
            if let Some((cb, action)) = cb {
                cb(action);
            }
            0
        }
        WM_SETCURSOR => {
            // LOWORD(lparam) == HTCLIENT: pointer is over our client area.
            if (lparam as u32 & 0xFFFF) == HTCLIENT {
                let over_button = PILL.lock().unwrap().as_ref().map(|p| p.hover != 0).unwrap_or(false);
                let cur = LoadCursorW(std::ptr::null_mut(), if over_button { IDC_HAND } else { IDC_ARROW });
                SetCursor(cur);
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
} // mod win

#[cfg(windows)]
pub use win::{
    client_size, covered_by_sibling, debug_rects, detach, dpi_scale, init, parent_hwnd, raise,
    refresh, screen_rect, update,
};
