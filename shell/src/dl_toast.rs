//! 0.7.41: 360-style download toast — a floating card at the bottom-right corner of the main
//! window that pops when a page download starts, tracks progress, then switches to a
//! "下载完成" card with 打开 / 打开文件夹 buttons and auto-dismisses after a few seconds.
//!
//! Why a native layered window: the main window is a CEF Views linear layout (root BoxLayout
//! with content + bars), there is no absolute-position overlay that can sit on top of the
//! page. Same technique as `space_preview.rs` / `aura.rs`: `WS_POPUP` + `WS_EX_LAYERED |
//! WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, owned by the main window (stays above it, hides
//! with it, never steals focus or the taskbar), painted into a 32-bit DIB with per-pixel
//! alpha via `UpdateLayeredWindow`.
//!
//! UI-thread only. `notify` is called from the download-bar UI task on every download
//! state change; a 200 ms timer handles hover pause + auto-dismiss.

use crate::downloads;

/// Visual state of the toast card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Downloading,
    Done,
    Failed,
}

/// Card actions (hit-test targets).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Open,
    Reveal,
    Close,
    Downloads,
}

/// Text content of the toast — pure data so it can be unit-tested without Win32.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Content {
    pub id: u32,
    pub kind: Kind,
    pub title: String,
    pub name: String,
    pub detail: String,
    pub path: String,
    pub percent: i32,
}

/// Map a download record to the card content (360-style wording: size on the done card,
/// percent + transferred/total while downloading).
pub fn content_for(it: &downloads::Item) -> Content {
    let name = if it.name.is_empty() {
        "未知文件".to_string()
    } else {
        it.name.clone()
    };
    let (kind, title, detail, percent) = match it.state.as_str() {
        "done" => (
            Kind::Done,
            "下载完成".to_string(),
            format!(
                "{} · 已保存到下载文件夹",
                downloads::human_size(it.total.max(it.received))
            ),
            100,
        ),
        "interrupted" => (
            Kind::Failed,
            "下载中断".to_string(),
            format!("已接收 {}", downloads::human_size(it.received)),
            it.percent.clamp(0, 100),
        ),
        "canceled" => (
            Kind::Failed,
            "已取消下载".to_string(),
            String::new(),
            it.percent.clamp(0, 100),
        ),
        "paused" => (
            Kind::Downloading,
            "已暂停下载".to_string(),
            if it.total > 0 {
                format!("{}% · 已暂停", it.percent.clamp(0, 100))
            } else {
                format!("已下载 {}", downloads::human_size(it.received))
            },
            it.percent.clamp(0, 100),
        ),
        _ => (
            Kind::Downloading,
            "正在下载".to_string(),
            if it.total > 0 {
                format!(
                    "{}% · {} / {}",
                    it.percent.clamp(0, 100),
                    downloads::human_size(it.received),
                    downloads::human_size(it.total)
                )
            } else {
                format!("已下载 {}", downloads::human_size(it.received))
            },
            it.percent.clamp(0, 100),
        ),
    };
    Content {
        id: it.id,
        kind,
        title,
        name,
        detail,
        path: it.path.clone(),
        percent,
    }
}

/// `notify` from the UI download task: show/refresh the toast for `item`.
#[cfg(not(windows))]
pub fn notify(_item: &downloads::Item) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(state: &str) -> downloads::Item {
        downloads::Item {
            id: 7,
            name: "模板.xlsx".into(),
            path: "C:/Users/x/Downloads/模板.xlsx".into(),
            state: state.into(),
            received: 2048,
            total: 4096,
            percent: 50,
            ..Default::default()
        }
    }

    #[test]
    fn content_maps_each_state() {
        let done = content_for(&it("done"));
        assert_eq!(done.kind, Kind::Done);
        assert_eq!(done.title, "下载完成");
        assert_eq!(done.detail, "4.0 KB · 已保存到下载文件夹");
        assert_eq!(done.percent, 100);

        let down = content_for(&it("downloading"));
        assert_eq!(down.kind, Kind::Downloading);
        assert_eq!(down.title, "正在下载");
        assert_eq!(down.detail, "50% · 2.0 KB / 4.0 KB");

        let all = content_for(&downloads::Item {
            total: 0,
            received: 1024,
            percent: 0,
            state: "downloading".into(),
            ..it("downloading")
        });
        assert_eq!(all.detail, "已下载 1.0 KB");

        let paused = content_for(&it("paused"));
        assert_eq!(paused.kind, Kind::Downloading);
        assert_eq!(paused.title, "已暂停下载");

        let broken = content_for(&it("interrupted"));
        assert_eq!(broken.kind, Kind::Failed);
        assert_eq!(broken.title, "下载中断");
        let canceled = content_for(&it("canceled"));
        assert_eq!(canceled.kind, Kind::Failed);
        assert_eq!(canceled.title, "已取消下载");
    }
}

// ------------------------------------------------------------------ Windows implementation

#[cfg(windows)]
mod win {
    use super::{content_for, Action, Content, Kind};
    use crate::downloads;
    use crate::space_preview::{colorref, over};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
        SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO,
        BITMAPINFOHEADER, BLENDFUNCTION, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_CENTER,
        DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DIB_RGB_COLORS,
        FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HGDIOBJ, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, GetCursorPos, GetWindowRect, KillTimer,
        RegisterClassExW, SetTimer, SetWindowPos, ShowWindow, UpdateLayeredWindow, SWP_NOACTIVATE,
        SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNA, ULW_ALPHA, WM_ERASEBKGND,
        WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };

    const CLASS_NAME: &str = "RmbDlToast";
    const TIMER_ID: usize = 1;
    /// Auto-dismiss delay once the card reaches a terminal state (hover pauses it).
    const DONE_HOLD: Duration = Duration::from_secs(10);
    const HOVER_HOLD: Duration = Duration::from_millis(1400);

    // Card metrics in DIP (multiplied by the window DPI scale at paint time).
    const PAD: f32 = 12.0; // room for the soft shadow around the card
    const CARD_W: f32 = 356.0;
    const CARD_H: f32 = 114.0;
    const RADIUS: f32 = 10.0;

    /// 0xRRGGBB colours for the card in the current shell theme.
    struct Look {
        card_bg: u32,
        card_border: u32,
        title: u32,
        name: u32,
        muted: u32,
        accent: u32,
        accent_hover: u32,
        on_accent: u32,
        success: u32,
        danger: u32,
        on_icon: u32,
        secondary_bg: u32,
        secondary_hover: u32,
        secondary_text: u32,
        track: u32,
        close_hover: u32,
    }

    fn look() -> Look {
        if crate::ui_theme::is_dark() {
            Look {
                card_bg: 0x303134,
                card_border: 0x5F6368,
                title: 0xE8EAED,
                name: 0xE8EAED,
                muted: 0xBDC1C6,
                accent: 0x8AB4F8,
                accent_hover: 0xAECBFA,
                on_accent: 0x202124,
                success: 0x81C995,
                danger: 0xF28B82,
                on_icon: 0x202124,
                secondary_bg: 0x3C4043,
                secondary_hover: 0x4A4D51,
                secondary_text: 0xE8EAED,
                track: 0x5F6368,
                close_hover: 0x3C4043,
            }
        } else {
            Look {
                card_bg: 0xFFFFFF,
                card_border: 0xDADCE0,
                title: 0x1F1F1F,
                name: 0x3C4043,
                muted: 0x5F6368,
                accent: 0x1A73E8,
                accent_hover: 0x1765CC,
                on_accent: 0xFFFFFF,
                success: 0x188038,
                danger: 0xC42B1C,
                on_icon: 0xFFFFFF,
                secondary_bg: 0xEFF1F3,
                secondary_hover: 0xE1E4E8,
                secondary_text: 0x1F1F1F,
                track: 0xE1E4E8,
                close_hover: 0xEDEFF1,
            }
        }
    }

    #[derive(Clone, Copy)]
    struct Geom {
        scale: f32,
        w: i32,
        h: i32,
        card: (f32, f32, f32, f32),
        radius: f32,
        icon_c: (f32, f32),
        icon_r: f32,
        title_r: RECT,
        name_r: RECT,
        detail_r: RECT,
        title_px: i32,
        name_px: i32,
        detail_px: i32,
        btn_px: i32,
        btn: Option<(f32, f32, f32, f32)>,
        btn2: Option<(f32, f32, f32, f32)>,
        close: (f32, f32, f32, f32),
        close_c: (f32, f32),
        close_r: f32,
        bar: (f32, f32, f32, f32),
    }

    fn geom(scale: f32, kind: Kind) -> Geom {
        let s = |v: f32| v * scale;
        let px = |v: f32| (v * scale).round() as i32;
        let pad = px(PAD);
        let cw = px(CARD_W);
        let ch = px(CARD_H);
        let x0 = pad as f32;
        let y0 = pad as f32;
        let x1 = x0 + cw as f32;
        let y1 = y0 + ch as f32;
        let tx = x0 + s(64.0);
        let title_top = y0 as i32 + px(12.0);
        let name_top = y0 as i32 + px(35.0);
        let detail_top = y0 as i32 + px(55.0);
        let btn_top = y0 + s(81.0);
        let btn_bottom = btn_top + s(28.0);
        let (btn, btn2) = match kind {
            Kind::Done => (
                Some((tx, btn_top, tx + s(64.0), btn_bottom)),
                Some((tx + s(72.0), btn_top, tx + s(168.0), btn_bottom)),
            ),
            Kind::Failed => (
                Some((tx, btn_top, tx + s(88.0), btn_bottom)),
                None,
            ),
            Kind::Downloading => (None, None),
        };
        let close_x1 = x1 - s(10.0);
        let close_x0 = close_x1 - s(28.0);
        let close_y0 = y0 + s(8.0);
        let close_y1 = close_y0 + s(28.0);
        Geom {
            scale,
            w: cw + 2 * pad,
            h: ch + 2 * pad,
            card: (x0, y0, x1, y1),
            radius: s(RADIUS),
            icon_c: (x0 + s(36.0), y0 + s(40.0)),
            icon_r: s(17.5),
            title_r: RECT {
                left: tx as i32,
                top: title_top,
                right: (x1 - s(44.0)) as i32,
                bottom: title_top + px(22.0),
            },
            name_r: RECT {
                left: tx as i32,
                top: name_top,
                right: (x1 - s(16.0)) as i32,
                bottom: name_top + px(19.0),
            },
            detail_r: RECT {
                left: tx as i32,
                top: detail_top,
                right: (x1 - s(16.0)) as i32,
                bottom: detail_top + px(18.0),
            },
            title_px: px(14.0),
            name_px: px(12.5),
            detail_px: px(11.5),
            btn_px: px(12.5),
            btn,
            btn2,
            close: (close_x0, close_y0, close_x1, close_y1),
            close_c: ((close_x0 + close_x1) * 0.5, (close_y0 + close_y1) * 0.5),
            close_r: s(13.0),
            bar: (tx, y0 + s(88.0), x1 - s(20.0), y0 + s(94.0)),
        }
    }

    fn in_rect(r: (f32, f32, f32, f32), x: f32, y: f32) -> bool {
        x >= r.0 && x <= r.2 && y >= r.1 && y <= r.3
    }

    fn hit(g: &Geom, kind: Kind, x: f32, y: f32) -> Option<Action> {
        if in_rect(g.close, x, y) {
            return Some(Action::Close);
        }
        match kind {
            Kind::Done => {
                if let Some(r) = g.btn {
                    if in_rect(r, x, y) {
                        return Some(Action::Open);
                    }
                }
                if let Some(r) = g.btn2 {
                    if in_rect(r, x, y) {
                        return Some(Action::Reveal);
                    }
                }
            }
            Kind::Failed => {
                if let Some(r) = g.btn {
                    if in_rect(r, x, y) {
                        return Some(Action::Downloads);
                    }
                }
            }
            Kind::Downloading => {}
        }
        None
    }

    fn primary_action(kind: Kind) -> Action {
        match kind {
            Kind::Failed => Action::Downloads,
            _ => Action::Open,
        }
    }

    // ---- software raster (anti-aliased SDF shapes into the premultiplied BGRA buffer)

    fn sdf_round_rect(x: f32, y: f32, r: (f32, f32, f32, f32), rad: f32) -> f32 {
        let cx = (r.0 + r.2) * 0.5;
        let cy = (r.1 + r.3) * 0.5;
        let hx = ((r.2 - r.0) * 0.5 - rad).max(0.0);
        let hy = ((r.3 - r.1) * 0.5 - rad).max(0.0);
        let qx = (x - cx).abs() - hx;
        let qy = (y - cy).abs() - hy;
        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
        outside + qx.max(qy).min(0.0) - rad
    }

    fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
        let vx = bx - ax;
        let vy = by - ay;
        let t = (((px - ax) * vx + (py - ay) * vy) / (vx * vx + vy * vy).max(1e-6)).clamp(0.0, 1.0);
        ((px - (ax + vx * t)).powi(2) + (py - (ay + vy * t)).powi(2)).sqrt()
    }

    fn blend_at(buf: &mut [u32], w: usize, h: usize, x: i32, y: i32, rgb: u32, a: f32) {
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 || a <= 0.0 {
            return;
        }
        let idx = y as usize * w + x as usize;
        buf[idx] = over(buf[idx], rgb, a);
    }

    fn fill_round_rect(
        buf: &mut [u32],
        w: usize,
        h: usize,
        r: (f32, f32, f32, f32),
        rad: f32,
        rgb: u32,
        alpha: f32,
    ) {
        let x0 = (r.0.floor() as i32).max(0);
        let y0 = (r.1.floor() as i32).max(0);
        let x1 = (r.2.ceil() as i32).min(w as i32);
        let y1 = (r.3.ceil() as i32).min(h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let d = sdf_round_rect(px as f32 + 0.5, py as f32 + 0.5, r, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                blend_at(buf, w, h, px, py, rgb, cov * alpha);
            }
        }
    }

    fn stroke_round_rect(
        buf: &mut [u32],
        w: usize,
        h: usize,
        r: (f32, f32, f32, f32),
        rad: f32,
        width: f32,
        rgb: u32,
        alpha: f32,
    ) {
        let hw = width * 0.5;
        let x0 = ((r.0 - width).floor() as i32).max(0);
        let y0 = ((r.1 - width).floor() as i32).max(0);
        let x1 = ((r.2 + width).ceil() as i32).min(w as i32);
        let y1 = ((r.3 + width).ceil() as i32).min(h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let d = sdf_round_rect(px as f32 + 0.5, py as f32 + 0.5, r, rad);
                let cov = (hw + 0.5 - (d + hw).abs()).clamp(0.0, 1.0);
                blend_at(buf, w, h, px, py, rgb, cov * alpha);
            }
        }
    }

    fn fill_circle(buf: &mut [u32], w: usize, h: usize, c: (f32, f32), r: f32, rgb: u32) {
        let x0 = ((c.0 - r - 1.0).floor() as i32).max(0);
        let y0 = ((c.1 - r - 1.0).floor() as i32).max(0);
        let x1 = ((c.0 + r + 1.0).ceil() as i32).min(w as i32);
        let y1 = ((c.1 + r + 1.0).ceil() as i32).min(h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - c.0;
                let dy = py as f32 + 0.5 - c.1;
                let cov = (0.5 - ((dx * dx + dy * dy).sqrt() - r)).clamp(0.0, 1.0);
                blend_at(buf, w, h, px, py, rgb, cov);
            }
        }
    }

    /// Progress ring: full track ring + accent arc starting at 12 o'clock, clockwise.
    fn ring(
        buf: &mut [u32],
        w: usize,
        h: usize,
        c: (f32, f32),
        r: f32,
        stroke: f32,
        fraction: Option<f32>,
        track_rgb: u32,
        arc_rgb: u32,
    ) {
        let hw = stroke * 0.5;
        let x0 = ((c.0 - r - stroke).floor() as i32).max(0);
        let y0 = ((c.1 - r - stroke).floor() as i32).max(0);
        let x1 = ((c.0 + r + stroke).ceil() as i32).min(w as i32);
        let y1 = ((c.1 + r + stroke).ceil() as i32).min(h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - c.0;
                let dy = py as f32 + 0.5 - c.1;
                let d = (dx * dx + dy * dy).sqrt() - r;
                let cov = (hw + 0.5 - d.abs()).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let mut rgb = track_rgb;
                if let Some(f) = fraction {
                    // angle from 12 o'clock, clockwise, in [0, 1)
                    let mut a = dx.atan2(-dy) / (std::f32::consts::PI * 2.0);
                    if a < 0.0 {
                        a += 1.0;
                    }
                    if a <= f {
                        rgb = arc_rgb;
                    }
                }
                blend_at(buf, w, h, px, py, rgb, cov);
            }
        }
    }

    fn stroke_line(
        buf: &mut [u32],
        w: usize,
        h: usize,
        a: (f32, f32),
        b: (f32, f32),
        width: f32,
        rgb: u32,
    ) {
        let pad = width + 1.0;
        let x0 = (a.0.min(b.0) - pad).floor().max(0.0) as i32;
        let y0 = (a.1.min(b.1) - pad).floor().max(0.0) as i32;
        let x1 = (a.0.max(b.0) + pad).ceil().min(w as f32) as i32;
        let y1 = (a.1.max(b.1) + pad).ceil().min(h as f32) as i32;
        let hw = width * 0.5;
        for py in y0..y1 {
            for px in x0..x1 {
                let d = dist_segment(px as f32 + 0.5, py as f32 + 0.5, a.0, a.1, b.0, b.1) - hw;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                blend_at(buf, w, h, px, py, rgb, cov);
            }
        }
    }

    struct Toast {
        hwnd: HWND,
        dib: HBITMAP,
        dib_dc: HDC,
        dib_prev: HGDIOBJ,
        dib_bits: *mut u32,
        dib_w: i32,
        dib_h: i32,
        buf: Vec<u32>,
        visible: bool,
        content: Option<Content>,
        deadline: Option<Instant>,
        hovering: bool,
        hover: Option<Action>,
        placed: (i32, i32, i32, i32),
        scale: f32,
    }
    unsafe impl Send for Toast {}

    static TOAST: Mutex<Option<Toast>> = Mutex::new(None);
    static REG: OnceLock<bool> = OnceLock::new();
    /// 0.7.42: true while a click action is being dispatched (the TOAST lock is NOT held then).
    /// Nested messages pumped by Windows (e.g. the security prompt that ShellExecute shows for
    /// a freshly downloaded exe) arrive on this same thread and must be ignored instead of
    /// touching the toast state re-entrantly.
    static ACTING: AtomicBool = AtomicBool::new(false);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => 1,
            WM_MOUSEMOVE => {
                if ACTING.load(Ordering::SeqCst) {
                    return 0;
                }
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let mut guard = TOAST.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = guard.as_mut() {
                    if !t.visible {
                        return 0;
                    }
                    if let Some(c) = t.content.as_ref() {
                        let g = geom(t.scale, c.kind);
                        let h = hit(&g, c.kind, x as f32, y as f32);
                        let over_card = in_rect(g.card, x as f32, y as f32);
                        if h != t.hover || over_card != t.hovering {
                            t.hover = h;
                            t.hovering = over_card;
                            paint(t);
                        }
                    }
                }
                0
            }
            WM_LBUTTONDOWN => {
                // 0.7.42: never call shell_open / reveal / open_downloads_window while holding
                // the TOAST lock. ShellExecute pumps a nested message loop for downloaded exes
                // (zone / SmartScreen prompt); those messages come back into this wnd_proc on
                // the same thread and would deadlock on the non-reentrant Mutex.
                if ACTING.swap(true, Ordering::SeqCst) {
                    return 0;
                }
                let x = (lparam & 0xFFFF) as i16 as f32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                let job = {
                    let mut guard = TOAST.lock().unwrap_or_else(|e| e.into_inner());
                    guard.as_mut().and_then(|t| take_click(t, x, y))
                };
                match job {
                    Some((Action::Open, path)) if !path.is_empty() => {
                        spawn_shell(move || {
                            let _ = crate::shell_open(&path);
                        });
                    }
                    Some((Action::Reveal, path)) if !path.is_empty() => {
                        spawn_shell(move || {
                            let _ = crate::platform::reveal_in_explorer(&path);
                        });
                    }
                    Some((Action::Downloads, _)) => {
                        crate::ui_windows::open_downloads_window();
                    }
                    _ => {}
                }
                ACTING.store(false, Ordering::SeqCst);
                0
            }
            WM_TIMER => {
                if wparam == TIMER_ID && !ACTING.load(Ordering::SeqCst) {
                    tick();
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn register_class() -> bool {
        unsafe {
            let name = wide(CLASS_NAME);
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

    fn ensure(guard: &mut Option<Toast>) -> bool {
        if guard.is_some() {
            return true;
        }
        if !*REG.get_or_init(register_class) {
            return false;
        }
        unsafe {
            let name = wide(CLASS_NAME);
            let title = wide("");
            let owner = crate::main_window_hwnd().unwrap_or(std::ptr::null_mut());
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                owner,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return false;
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
            let mut dpi = if !owner.is_null() {
                GetDpiForWindow(owner)
            } else {
                0
            };
            if dpi == 0 {
                dpi = GetDpiForSystem();
            }
            if dpi == 0 {
                dpi = 96;
            }
            *guard = Some(Toast {
                hwnd,
                dib: std::ptr::null_mut(),
                dib_dc: std::ptr::null_mut(),
                dib_prev: std::ptr::null_mut(),
                dib_bits: std::ptr::null_mut(),
                dib_w: 0,
                dib_h: 0,
                buf: Vec::new(),
                visible: false,
                content: None,
                deadline: None,
                hovering: false,
                hover: None,
                placed: (0, 0, 0, 0),
                scale: dpi as f32 / 96.0,
            });
        }
        true
    }

    unsafe fn free_dib(t: &mut Toast) {
        if !t.dib.is_null() {
            if !t.dib_dc.is_null() {
                SelectObject(t.dib_dc, t.dib_prev);
                DeleteDC(t.dib_dc);
            }
            DeleteObject(t.dib);
        }
        t.dib = std::ptr::null_mut();
        t.dib_dc = std::ptr::null_mut();
        t.dib_prev = std::ptr::null_mut();
        t.dib_bits = std::ptr::null_mut();
        t.dib_w = 0;
        t.dib_h = 0;
    }

    unsafe fn ensure_dib(t: &mut Toast, w: i32, h: i32) -> bool {
        if t.dib_w == w && t.dib_h == h && !t.dib.is_null() {
            return true;
        }
        free_dib(t);
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return false;
        }
        let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            DeleteDC(dc);
            return false;
        }
        t.dib_prev = SelectObject(dc, bmp);
        t.dib = bmp;
        t.dib_dc = dc;
        t.dib_bits = bits as *mut u32;
        t.dib_w = w;
        t.dib_h = h;
        true
    }

    unsafe fn draw_text(
        hdc: HDC,
        text: &str,
        px: i32,
        weight: i32,
        color: u32,
        mut r: RECT,
        flags: u32,
    ) {
        if text.is_empty() {
            return;
        }
        let font = CreateFontW(
            -px.max(1),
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
        );
        let old = SelectObject(hdc, font);
        SetTextColor(hdc, colorref(color));
        let w = wide(text);
        DrawTextW(hdc, w.as_ptr(), -1, &mut r, flags);
        SelectObject(hdc, old);
        DeleteObject(font);
    }

    /// Window top-left so the card sits at the bottom-right of the main window, above the
    /// bottom download bar. Falls back to the primary work-area corner if there is no window.
    unsafe fn place(g: &Geom) -> (i32, i32) {
        let inset = (16.0 * g.scale).round() as i32;
        let bottom_gap = (56.0 * g.scale).round() as i32;
        if let Some(main) = crate::main_window_hwnd() {
            if !main.is_null() {
                let mut rc = RECT::default();
                if GetWindowRect(main, &mut rc) != 0 && rc.right > rc.left {
                    return (rc.right - g.w - inset, rc.bottom - g.h - bottom_gap);
                }
            }
        }
        (inset, inset)
    }

    unsafe fn paint(t: &mut Toast) {
        let Some(c) = t.content.clone() else {
            return;
        };
        let g = geom(t.scale, c.kind);
        let look = look();
        if !ensure_dib(t, g.w, g.h) {
            return;
        }
        let w = g.w as usize;
        let h = g.h as usize;
        t.buf.clear();
        t.buf.resize(w * h, 0);
        let s = g.scale;
        {
            let buf = &mut t.buf[..];
            // Soft shadow under the card (SDF distance falloff, premultiplied black).
            let blur = 9.0 * s;
            let dy = 2.0 * s;
            for py in 0..h {
                for px in 0..w {
                    let d = sdf_round_rect(px as f32 + 0.5, py as f32 + 0.5 - dy, g.card, g.radius);
                    if d > blur {
                        continue;
                    }
                    let a = if d <= 0.0 {
                        1.0
                    } else {
                        (1.0 - d / blur).powi(2)
                    };
                    let a = a * 0.22;
                    if a > 0.004 {
                        let idx = py * w + px;
                        buf[idx] = over(buf[idx], 0x000000, a);
                    }
                }
            }
            fill_round_rect(buf, w, h, g.card, g.radius, look.card_bg, 1.0);
            stroke_round_rect(buf, w, h, g.card, g.radius, (1.0 * s).max(1.0), look.card_border, 1.0);

            // Left status icon.
            match c.kind {
                Kind::Done => {
                    fill_circle(buf, w, h, g.icon_c, g.icon_r, look.success);
                    let cx = g.icon_c.0;
                    let cy = g.icon_c.1;
                    let r = g.icon_r;
                    stroke_line(
                        buf,
                        w,
                        h,
                        (cx - r * 0.42, cy + r * 0.02),
                        (cx - r * 0.10, cy + r * 0.34),
                        2.1 * s,
                        look.on_icon,
                    );
                    stroke_line(
                        buf,
                        w,
                        h,
                        (cx - r * 0.10, cy + r * 0.34),
                        (cx + r * 0.44, cy - r * 0.30),
                        2.1 * s,
                        look.on_icon,
                    );
                }
                Kind::Downloading => {
                    let stroke = 3.4 * s;
                    let ring_r = g.icon_r - stroke * 0.5;
                    let frac = (c.percent as f32 / 100.0).clamp(0.0, 1.0);
                    ring(
                        buf,
                        w,
                        h,
                        g.icon_c,
                        ring_r,
                        stroke,
                        Some(frac),
                        look.track,
                        look.accent,
                    );
                }
                Kind::Failed => {
                    fill_circle(buf, w, h, g.icon_c, g.icon_r, look.danger);
                    let cx = g.icon_c.0;
                    let cy = g.icon_c.1;
                    let r = g.icon_r;
                    // exclamation mark: bar + dot
                    let bw = 2.4 * s;
                    let bar = (cx - bw, cy - r * 0.52, cx + bw, cy + r * 0.12);
                    fill_round_rect(buf, w, h, bar, bw, look.on_icon, 1.0);
                    fill_circle(buf, w, h, (cx, cy + r * 0.40), 1.6 * s, look.on_icon);
                }
            }

            // Action buttons (Done: 打开 / 打开文件夹 · Failed: 查看下载).
            if let Some(r) = g.btn {
                let hovered = t.hover == Some(primary_action(c.kind));
                let bg = if hovered { look.accent_hover } else { look.accent };
                fill_round_rect(buf, w, h, r, 6.0 * s, bg, 1.0);
            }
            if let Some(r) = g.btn2 {
                let hovered = t.hover == Some(Action::Reveal);
                let bg = if hovered {
                    look.secondary_hover
                } else {
                    look.secondary_bg
                };
                fill_round_rect(buf, w, h, r, 6.0 * s, bg, 1.0);
            }

            // Progress bar while downloading.
            if c.kind == Kind::Downloading {
                let r = g.bar;
                let rad = (r.3 - r.1) * 0.5;
                fill_round_rect(buf, w, h, r, rad, look.track, 1.0);
                let frac = (c.percent as f32 / 100.0).clamp(0.0, 1.0);
                let full = r.2 - r.0;
                if frac > 0.0 {
                    let fill_w = (full * frac).max((r.3 - r.1) * 2.0);
                    let fr = (r.0, r.1, (r.0 + fill_w).min(r.2), r.3);
                    fill_round_rect(buf, w, h, fr, rad, look.accent, 1.0);
                }
            }

            // Close (✕) — light circle on hover.
            if t.hover == Some(Action::Close) {
                fill_circle(buf, w, h, g.close_c, g.close_r, look.close_hover);
            }
            let arm = 5.0 * s;
            let cc = g.close_c;
            let col = if t.hover == Some(Action::Close) {
                look.title
            } else {
                look.muted
            };
            stroke_line(
                buf,
                w,
                h,
                (cc.0 - arm, cc.1 - arm),
                (cc.0 + arm, cc.1 + arm),
                1.35 * s,
                col,
            );
            stroke_line(
                buf,
                w,
                h,
                (cc.0 - arm, cc.1 + arm),
                (cc.0 + arm, cc.1 - arm),
                1.35 * s,
                col,
            );
        }

        // Raster → DIB.
        {
            let dst = std::slice::from_raw_parts_mut(t.dib_bits, w * h);
            dst.copy_from_slice(&t.buf[..w * h]);
        }

        // GDI text pass, then restore the alpha bytes the raster computed (GDI clears them).
        unsafe {
            let hdc = t.dib_dc;
            SetBkMode(hdc, TRANSPARENT as i32);
            let flags = DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS;
            draw_text(
                hdc,
                &c.title,
                g.title_px,
                FW_SEMIBOLD as i32,
                look.title,
                g.title_r,
                flags,
            );
            draw_text(
                hdc,
                &c.name,
                g.name_px,
                FW_NORMAL as i32,
                look.name,
                g.name_r,
                flags,
            );
            draw_text(
                hdc,
                &c.detail,
                g.detail_px,
                FW_NORMAL as i32,
                look.muted,
                g.detail_r,
                flags,
            );
            if let Some(r) = g.btn {
                let rect = RECT {
                    left: r.0 as i32,
                    top: r.1 as i32,
                    right: r.2 as i32,
                    bottom: r.3 as i32,
                };
                let label = match c.kind {
                    Kind::Done => "打开",
                    _ => "查看下载",
                };
                draw_text(
                    hdc,
                    label,
                    g.btn_px,
                    FW_SEMIBOLD as i32,
                    look.on_accent,
                    rect,
                    flags & !DT_LEFT | DT_CENTER,
                );
            }
            if let Some(r) = g.btn2 {
                let rect = RECT {
                    left: r.0 as i32,
                    top: r.1 as i32,
                    right: r.2 as i32,
                    bottom: r.3 as i32,
                };
                draw_text(
                    hdc,
                    "打开文件夹",
                    g.btn_px,
                    FW_NORMAL as i32,
                    look.secondary_text,
                    rect,
                    flags & !DT_LEFT | DT_CENTER,
                );
            }
            let n = w * h;
            let dst = std::slice::from_raw_parts_mut(t.dib_bits, n);
            for i in 0..n {
                dst[i] = (dst[i] & 0x00FF_FFFF) | (t.buf[i] & 0xFF00_0000);
            }
        }

        // Position + present.
        unsafe {
            let (x, y) = place(&g);
            let placed = (x, y, g.w, g.h);
            if t.placed != placed || !t.visible {
                SetWindowPos(
                    t.hwnd,
                    std::ptr::null_mut(),
                    x,
                    y,
                    g.w,
                    g.h,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
                );
                t.placed = placed;
            }
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let dst_pt = POINT { x, y };
            let size = SIZE { cx: g.w, cy: g.h };
            let src_pt = POINT { x: 0, y: 0 };
            let ok = UpdateLayeredWindow(
                t.hwnd,
                std::ptr::null_mut(),
                &dst_pt,
                &size,
                t.dib_dc,
                &src_pt,
                0,
                &blend,
                ULW_ALPHA,
            );
            if ok == 0 {
                crate::rmb_log!("[rmb-download] toast UpdateLayeredWindow failed");
                return;
            }
            if !t.visible {
                t.visible = true;
                ShowWindow(t.hwnd, SW_SHOWNA);
            }
        }
    }

    unsafe fn hide_toast(t: &mut Toast) {
        if t.visible {
            t.visible = false;
            t.deadline = None;
            t.hover = None;
            t.hovering = false;
            ShowWindow(t.hwnd, SW_HIDE);
            KillTimer(t.hwnd, TIMER_ID);
        }
    }

    /// Hit-test a click on the card. Hides the card immediately (so it is gone before any
    /// shell call runs) and returns the action to perform — the caller releases the lock
    /// first. `None` when the click missed every target.
    unsafe fn take_click(t: &mut Toast, x: f32, y: f32) -> Option<(Action, String)> {
        let c = t.content.clone()?;
        let g = geom(t.scale, c.kind);
        let action = hit(&g, c.kind, x, y)?;
        hide_toast(t);
        Some((action, c.path))
    }

    /// Run a ShellExecute-based action on a worker thread: ShellExecute pumps a nested message
    /// loop while Windows checks a freshly downloaded exe, which has no business running
    /// inside our window procedure (it froze the whole UI thread in 0.7.41).
    fn spawn_shell(f: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                );
            }
            f();
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        });
    }

    fn tick() {
        let mut guard = TOAST.lock().unwrap();
        let Some(t) = guard.as_mut() else {
            return;
        };
        if !t.visible {
            return;
        }
        let Some(c) = t.content.clone() else {
            return;
        };
        let g = geom(t.scale, c.kind);
        unsafe {
            // Where is the pointer? (window-local physical px)
            let mut pt = POINT::default();
            let mut wr = RECT::default();
            let ok = GetCursorPos(&mut pt) != 0 && GetWindowRect(t.hwnd, &mut wr) != 0;
            let (lx, ly) = if ok {
                ((pt.x - wr.left) as f32, (pt.y - wr.top) as f32)
            } else {
                (-1.0, -1.0)
            };
            let over = ok && in_rect(g.card, lx, ly);
            let h = if over { hit(&g, c.kind, lx, ly) } else { None };
            if h != t.hover || over != t.hovering {
                t.hover = h;
                t.hovering = over;
                paint(t);
            }
            if over {
                t.deadline = Some(Instant::now() + HOVER_HOLD);
            } else if let Some(d) = t.deadline {
                if Instant::now() >= d {
                    hide_toast(t);
                }
            }
        }
    }

    pub fn notify(item: &downloads::Item) {
        let c = content_for(item);
        let mut guard = TOAST.lock().unwrap();
        if !ensure(&mut guard) {
            return;
        }
        let Some(t) = guard.as_mut() else {
            return;
        };
        let prev = t.content.clone();
        // CEF can deliver a late update for an older download while a newer one is on screen
        // (e.g. the previous file's "done" arriving after the next click) — never let that
        // replace the toast of the current download.
        if let Some(cur) = prev.as_ref() {
            if t.visible && c.id < cur.id {
                return;
            }
        }
        let prev_kind = prev.as_ref().map(|x| x.kind);
        let new_kind = c.kind;
        t.content = Some(c);
        match new_kind {
            Kind::Done | Kind::Failed => {
                if prev_kind != Some(new_kind) || !t.visible {
                    t.deadline = Some(Instant::now() + DONE_HOLD);
                }
            }
            Kind::Downloading => {
                t.deadline = None;
            }
        }
        unsafe {
            SetTimer(t.hwnd, TIMER_ID, 200, None);
            paint(t);
        }
    }

}

#[cfg(windows)]
pub use win::notify;
