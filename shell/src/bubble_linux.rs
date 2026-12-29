//! Linux native overlay bubble: the X11 + Cairo twin of the Win32 GDI caption bubble
//! (`bubble.rs`, which is `#![cfg(windows)]`).
//!
//! Each bubble slot (main-window caption, shield hint, AI action bubble) is an
//! override-redirect top-level X11 window: borderless, never managed or focused, raised above
//! the browser window. The rounded card is drawn with Cairo (toy font API, Noto Sans CJK SC
//! when installed so Chinese labels render). `libXext` window shapes round the corners and
//! give the window an empty input region, so clicks on the bubble fall through to the page.
//!
//! No extra crates: `libcairo.so.2` and `libXext.so.6` are opened with `dlopen` like
//! `libX11.so.6` in `x11_linux.rs`. UI-thread only (same contract as `bubble.rs`).

// Mirrors every public entry point of `bubble.rs`; hint/action slots are currently only
// exercised by the Windows paths that call them.
#![allow(dead_code)]

use std::ffi::{c_char, c_int, c_ulong, c_void, CString};
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};

use crate::x11_linux::{self, Display, Visual, Window, XRectangle};

const SLOT_CHILD: usize = 0;
const SLOT_HINT: usize = 1;
const SLOT_ACTION: usize = 2;

const RTLD_NOW: c_int = 2;

extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[repr(C)]
struct CairoSurface {
    _p: [u8; 0],
}
#[repr(C)]
struct Cairo {
    _p: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TextExtents {
    x_bearing: f64,
    y_bearing: f64,
    width: f64,
    height: f64,
    x_advance: f64,
    y_advance: f64,
}

type FnXlibSurfaceCreate =
    unsafe extern "C" fn(*mut Display, c_ulong, *mut Visual, c_int, c_int) -> *mut CairoSurface;

/// Cairo functions used by the bubble (`cairo_t` / `cairo_surface_t` FFI).
struct CairoLib {
    xlib_surface_create: FnXlibSurfaceCreate,
    image_surface_create: unsafe extern "C" fn(c_int, c_int, c_int) -> *mut CairoSurface,
    surface_destroy: unsafe extern "C" fn(*mut CairoSurface),
    surface_flush: unsafe extern "C" fn(*mut CairoSurface),
    create: unsafe extern "C" fn(*mut CairoSurface) -> *mut Cairo,
    destroy: unsafe extern "C" fn(*mut Cairo),
    set_source_rgb: unsafe extern "C" fn(*mut Cairo, f64, f64, f64),
    rectangle: unsafe extern "C" fn(*mut Cairo, f64, f64, f64, f64),
    arc: unsafe extern "C" fn(*mut Cairo, f64, f64, f64, f64, f64),
    new_path: unsafe extern "C" fn(*mut Cairo),
    move_to: unsafe extern "C" fn(*mut Cairo, f64, f64),
    line_to: unsafe extern "C" fn(*mut Cairo, f64, f64),
    close_path: unsafe extern "C" fn(*mut Cairo),
    fill: unsafe extern "C" fn(*mut Cairo),
    select_font_face: unsafe extern "C" fn(*mut Cairo, *const c_char, c_int, c_int),
    set_font_size: unsafe extern "C" fn(*mut Cairo, f64),
    text_extents: unsafe extern "C" fn(*mut Cairo, *const c_char, *mut TextExtents),
    show_text: unsafe extern "C" fn(*mut Cairo, *const c_char),
}

unsafe fn sym<T>(handle: *mut c_void, name: &str) -> Option<T> {
    let c = CString::new(name).ok()?;
    let p = dlsym(handle, c.as_ptr());
    if p.is_null() {
        return None;
    }
    Some(std::mem::transmute_copy::<*mut c_void, T>(&p))
}

fn load_cairo() -> Option<CairoLib> {
    unsafe {
        let h = dlopen(b"libcairo.so.2\0".as_ptr() as *const c_char, RTLD_NOW);
        if h.is_null() {
            crate::dbg_ui!("[rmb-bubble] dlopen libcairo.so.2 failed");
            return None;
        }
        Some(CairoLib {
            xlib_surface_create: sym(h, "cairo_xlib_surface_create")?,
            image_surface_create: sym(h, "cairo_image_surface_create")?,
            surface_destroy: sym(h, "cairo_surface_destroy")?,
            surface_flush: sym(h, "cairo_surface_flush")?,
            create: sym(h, "cairo_create")?,
            destroy: sym(h, "cairo_destroy")?,
            set_source_rgb: sym(h, "cairo_set_source_rgb")?,
            rectangle: sym(h, "cairo_rectangle")?,
            arc: sym(h, "cairo_arc")?,
            new_path: sym(h, "cairo_new_path")?,
            move_to: sym(h, "cairo_move_to")?,
            line_to: sym(h, "cairo_line_to")?,
            close_path: sym(h, "cairo_close_path")?,
            fill: sym(h, "cairo_fill")?,
            select_font_face: sym(h, "cairo_select_font_face")?,
            set_font_size: sym(h, "cairo_set_font_size")?,
            text_extents: sym(h, "cairo_text_extents")?,
            show_text: sym(h, "cairo_show_text")?,
        })
    }
}

static CAIRO: OnceLock<Option<CairoLib>> = OnceLock::new();

fn cairo() -> Option<&'static CairoLib> {
    CAIRO.get_or_init(load_cairo).as_ref()
}

// ---------------------------------------------------------------- colours / layout

fn rgb(hex: u32) -> (f64, f64, f64) {
    (
        ((hex >> 16) & 0xFF) as f64 / 255.0,
        ((hex >> 8) & 0xFF) as f64 / 255.0,
        (hex & 0xFF) as f64 / 255.0,
    )
}

// Same colours as `bubble.rs`: ego-style white caption in light mode, dark card in dark mode.
fn bubble_bg() -> u32 {
    if crate::ui_theme::is_dark() {
        0x30_31_34
    } else {
        0xFF_FFFF
    }
}
fn bubble_border() -> u32 {
    if crate::ui_theme::is_dark() {
        0x5F_6368
    } else {
        0xDA_DCE0
    }
}
fn bubble_text() -> u32 {
    if crate::ui_theme::is_dark() {
        0xE8_EAED
    } else {
        0x1F_1F1F
    }
}
fn bubble_arrow() -> u32 {
    if crate::ui_theme::is_dark() {
        0xE8_EAED
    } else {
        0x20_2124
    }
}

/// CJK-capable family for the Cairo toy font API (fontconfig resolves the name).
fn font_family() -> &'static str {
    let noto = std::path::Path::new("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc")
        .exists()
        || std::path::Path::new("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc").exists();
    if noto {
        "Noto Sans CJK SC"
    } else {
        "sans"
    }
}

#[derive(Clone, Copy, Default)]
struct Layout {
    w: i32,
    h: i32,
    arrow_x: i32,
    arrow_y: i32,
    text_x: i32,
    baseline_y: f64,
    font_px: f64,
    scale: f32,
}

fn c_string(text: &str) -> CString {
    // Cairo strings are NUL-terminated UTF-8; labels never contain NUL, but stay panic-free.
    CString::new(text.replace('\0', " ")).unwrap_or_default()
}

/// Measured text box `(advance width, height, y_bearing)` of `text` at `font_px`.
fn measure_text(font_px: f64, text: &str) -> (f64, f64, f64) {
    let Some(cx) = cairo() else {
        // No Cairo at all: rough fallback so the card still has a sane size.
        return (text.chars().count() as f64 * font_px, font_px, -font_px * 0.8);
    };
    unsafe {
        let surf = (cx.image_surface_create)(0, 1, 1); // CAIRO_FORMAT_ARGB32
        if surf.is_null() {
            return (0.0, 0.0, 0.0);
        }
        let cr = (cx.create)(surf);
        if cr.is_null() {
            (cx.surface_destroy)(surf);
            return (0.0, 0.0, 0.0);
        }
        let fam = c_string(font_family());
        (cx.select_font_face)(cr, fam.as_ptr(), 0, 0); // NORMAL slant / weight
        (cx.set_font_size)(cr, font_px);
        let c = c_string(text);
        let mut e = TextExtents::default();
        (cx.text_extents)(cr, c.as_ptr(), &mut e);
        (cx.destroy)(cr);
        (cx.surface_destroy)(surf);
        (e.x_advance.max(e.width), e.height, e.y_bearing)
    }
}

/// Bubble geometry for `label`, same proportions as `bubble.rs::compute_layout`.
fn compute_layout(label: &str) -> Layout {
    let scale = 1.0f32;
    let s = scale as f64;
    let font_px = 12.5 * s;
    let (tw, th, yb) = measure_text(font_px, label);
    let pad_l = (8.0 * s).round() as i32;
    let pad_r = (10.0 * s).round() as i32;
    let arrow_w = (12.0 * s).round() as i32;
    let gap = (6.0 * s).round() as i32;
    let h = (26.0 * s).round() as i32;
    let tw_i = tw.ceil().max(0.0) as i32;
    let arrow_y = ((h - arrow_w) / 2).max(0);
    // Centre the glyph box vertically inside the card.
    let baseline_y = (h as f64 / 2.0) - (yb + th / 2.0);
    Layout {
        w: pad_l + arrow_w + gap + tw_i + pad_r,
        h,
        arrow_x: pad_l,
        arrow_y,
        text_x: pad_l + arrow_w + gap,
        baseline_y,
        font_px,
        scale,
    }
}

// ---------------------------------------------------------------- X11 overlay windows

struct Slot {
    win: Window,
    w: i32,
    h: i32,
    visible: bool,
    label: String,
    layout: Layout,
}

struct State {
    dpy: *mut Display,
    visual: *mut Visual,
    slots: [Option<Slot>; 3],
}

// Only touched from the UI thread, guarded by the mutex like `bubble.rs`'s statics.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    if cairo().is_none() {
        return None;
    }
    let x = x11_linux::lib()?;
    let mut guard = STATE.lock().ok()?;
    if guard.is_none() {
        let dpy = unsafe { (x.open_display)(ptr::null()) };
        if dpy.is_null() {
            return None;
        }
        let visual = x11_linux::default_visual(dpy);
        *guard = Some(State {
            dpy,
            visual,
            slots: [None, None, None],
        });
    }
    Some(f(guard.as_mut()?))
}

/// Rows of a rounded rectangle as `XRectangle`s (for `XShapeCombineRectangles`).
fn rounded_rect_rows(w: i32, h: i32, r: i32) -> Vec<XRectangle> {
    let r = r.min(w / 2).min(h / 2).max(0);
    let mut rows = Vec::new();
    if w <= 0 || h <= 0 {
        return rows;
    }
    if r == 0 {
        rows.push(XRectangle {
            x: 0,
            y: 0,
            width: w as u16,
            height: h as u16,
        });
        return rows;
    }
    for y in 0..r {
        let dy = r as f64 - (y as f64 + 0.5);
        let dx = ((r * r) as f64 - dy * dy).max(0.0).sqrt();
        let inset = ((r as f64 - dx).round() as i32).clamp(0, r - 1);
        let rw = (w - 2 * inset).max(1) as u16;
        rows.push(XRectangle {
            x: inset as i16,
            y: y as i16,
            width: rw,
            height: 1,
        });
        rows.push(XRectangle {
            x: inset as i16,
            y: (h - 1 - y) as i16,
            width: rw,
            height: 1,
        });
    }
    rows.push(XRectangle {
        x: 0,
        y: r as i16,
        width: w as u16,
        height: (h - 2 * r).max(1) as u16,
    });
    rows
}

/// Round the window to the card shape and give it an empty input region so every click falls
/// through to the page underneath. Without `libXext` the card is simply rectangular and
/// still never takes focus (override-redirect).
fn apply_shape(dpy: *mut Display, win: Window, w: i32, h: i32, r: i32) {
    let Some(ext) = x11_linux::xext() else { return };
    let mut rows = rounded_rect_rows(w, h, r);
    unsafe {
        // ShapeBounding = 0, ShapeSet = 0, Unsorted = 0
        (ext.shape_combine_rectangles)(
            dpy,
            win,
            0,
            0,
            0,
            rows.as_mut_ptr(),
            rows.len() as c_int,
            0,
            0,
        );
        // ShapeInput = 2 restricted to a single pixel far outside the window: the effective
        // input region is empty, so every click falls through to the page underneath. (An
        // empty rectangle list is rejected as BadValue by the server.)
        let mut nowhere = [XRectangle {
            x: -32000,
            y: -32000,
            width: 1,
            height: 1,
        }];
        (ext.shape_combine_rectangles)(
            dpy,
            win,
            2,
            0,
            0,
            nowhere.as_mut_ptr(),
            1,
            0,
            0,
        );
    }
}

unsafe fn rounded_path(cx: &CairoLib, cr: *mut Cairo, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    (cx.new_path)(cr);
    (cx.arc)(cr, x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    (cx.arc)(cr, x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    (cx.arc)(cr, x + r, y + h - r, r, FRAC_PI_2, PI);
    (cx.arc)(cr, x + r, y + r, r, PI, 1.5 * PI);
    (cx.close_path)(cr);
}

fn paint_slot(cx: &CairoLib, dpy: *mut Display, visual: *mut Visual, slot: &Slot) {
    if slot.w <= 0 || slot.h <= 0 {
        return;
    }
    unsafe {
        let surface = (cx.xlib_surface_create)(dpy, slot.win, visual, slot.w, slot.h);
        if surface.is_null() {
            return;
        }
        let cr = (cx.create)(surface);
        if cr.is_null() {
            (cx.surface_destroy)(surface);
            return;
        }
        let (w, h) = (slot.w as f64, slot.h as f64);
        let s = slot.layout.scale as f64;

        // 1 px border: fill the card with the border colour, then inset the rounded background.
        let (br, bg, bb) = rgb(bubble_border());
        (cx.set_source_rgb)(cr, br, bg, bb);
        (cx.rectangle)(cr, 0.0, 0.0, w, h);
        (cx.fill)(cr);
        let r = ((8.0 * s).round() - 1.0).max(1.0);
        rounded_path(cx, cr, 1.0, 1.0, w - 2.0, h - 2.0, r);
        let (br, bg, bb) = rgb(bubble_bg());
        (cx.set_source_rgb)(cr, br, bg, bb);
        (cx.fill)(cr);

        // Cursor arrow on the left (same 7-point shape as the Win32 bubble).
        let pts: [(f64, f64); 7] = [
            (0.0, 0.0),
            (0.0, 10.4),
            (2.5, 8.0),
            (4.3, 11.6),
            (6.0, 10.8),
            (4.3, 7.3),
            (7.5, 7.0),
        ];
        (cx.new_path)(cr);
        for (i, (px, py)) in pts.iter().enumerate() {
            let x = slot.layout.arrow_x as f64 + px * s;
            let y = slot.layout.arrow_y as f64 + py * s;
            if i == 0 {
                (cx.move_to)(cr, x, y);
            } else {
                (cx.line_to)(cr, x, y);
            }
        }
        (cx.close_path)(cr);
        let (ar, ag, ab) = rgb(bubble_arrow());
        (cx.set_source_rgb)(cr, ar, ag, ab);
        (cx.fill)(cr);

        // Label.
        let fam = c_string(font_family());
        (cx.select_font_face)(cr, fam.as_ptr(), 0, 0);
        (cx.set_font_size)(cr, slot.layout.font_px);
        let (tr, tg, tb) = rgb(bubble_text());
        (cx.set_source_rgb)(cr, tr, tg, tb);
        let text = c_string(&slot.label);
        (cx.move_to)(cr, slot.layout.text_x as f64, slot.layout.baseline_y);
        (cx.show_text)(cr, text.as_ptr());

        (cx.surface_flush)(surface);
        (cx.destroy)(cr);
        (cx.surface_destroy)(surface);
        x11_linux::flush(dpy);
    }
}

/// Show (or move / relabel) a slot at absolute root pixels `(sx, sy)`.
fn show_screen(idx: usize, mut sx: i32, mut sy: i32, label: &str) {
    let Some(cx) = cairo() else { return };
    let _ = with_state(|st| {
        let layout = match &st.slots[idx] {
            Some(s) if s.label == label && s.layout.w > 0 => s.layout,
            _ => compute_layout(label),
        };
        if idx != SLOT_CHILD {
            // Clamp top-level popups to the screen like the Win32 `place_popup`.
            if let Some((sw, sh)) = x11_linux::screen_size() {
                if sw > 0 && sx + layout.w > sw - 4 {
                    sx = (sw - layout.w - 4).max(4);
                }
                if sh > 0 && sy + layout.h > sh - 4 {
                    sy = (sh - layout.h - 4).max(4);
                }
            }
        }
        let dpy = st.dpy;
        let visual = st.visual;
        let radius = (8.0 * layout.scale).round() as i32;
        match &mut st.slots[idx] {
            Some(slot) => {
                let resized = slot.w != layout.w || slot.h != layout.h;
                slot.layout = layout;
                slot.label = label.to_string();
                if resized {
                    slot.w = layout.w;
                    slot.h = layout.h;
                    x11_linux::move_resize_window(dpy, slot.win, sx, sy, layout.w, layout.h);
                    apply_shape(dpy, slot.win, layout.w, layout.h, radius);
                } else {
                    x11_linux::move_window(dpy, slot.win, sx, sy);
                }
                if !slot.visible {
                    x11_linux::map_raised(dpy, slot.win);
                    slot.visible = true;
                }
                paint_slot(cx, dpy, visual, slot);
            }
            None => {
                let Some(win) =
                    x11_linux::create_overlay_window_on(dpy, sx, sy, layout.w, layout.h)
                else {
                    return;
                };
                apply_shape(dpy, win, layout.w, layout.h, radius);
                let slot = Slot {
                    win,
                    w: layout.w,
                    h: layout.h,
                    visible: true,
                    label: label.to_string(),
                    layout,
                };
                x11_linux::map_raised(dpy, win);
                paint_slot(cx, dpy, visual, &slot);
                st.slots[idx] = Some(slot);
            }
        }
    });
}

fn hide_slot(idx: usize) {
    let _ = with_state(|st| {
        if let Some(slot) = &mut st.slots[idx] {
            if slot.visible {
                x11_linux::unmap_window(st.dpy, slot.win);
                slot.visible = false;
                x11_linux::flush(st.dpy);
            }
        }
    });
}

// ---------------------------------------------------------------- public API (mirrors bubble.rs)

/// Nothing to create up front: Linux bubbles are lazily created override-redirect windows.
pub fn init(_parent: isize) {}

/// DIP size of the bubble for `label`.
pub fn measure(label: &str) -> (i32, i32) {
    let l = compute_layout(label);
    (l.w, l.h)
}

/// Show the main-window caption bubble at DIP client coordinates `(x, y)` of the main window.
pub fn show(x: i32, y: i32, label: &str) {
    let hwnd = crate::MAIN_WINDOW_HWND.load(Ordering::Relaxed);
    let (ox, oy) = x11_linux::window_geometry(hwnd)
        .map(|(gx, gy, _, _)| (gx, gy))
        .unwrap_or((0, 0));
    show_screen(SLOT_CHILD, ox + x, oy + y, label);
}

/// Hide the main-window bubble.
pub fn hide() {
    hide_slot(SLOT_CHILD);
}

/// Show the top-level hint popup at physical screen pixels `(x, y)`.
pub fn show_hint(x: i32, y: i32, label: &str) {
    show_screen(SLOT_HINT, x, y, label);
}

pub fn hide_hint() {
    hide_slot(SLOT_HINT);
}

/// Pixel size of the action bubble (same as `measure` on Linux, where DIP = px at 1x).
pub fn measure_px(label: &str) -> (i32, i32) {
    measure(label)
}

/// Show the AI action bubble at physical screen pixels `(x, y)`. `bounds` is only used by the
/// Win32 popup to dodge the shield hint; the Linux shell keeps a single label per slot.
pub fn show_action(x: i32, y: i32, label: &str, _bounds: Option<(i32, i32, i32, i32)>) {
    show_screen(SLOT_ACTION, x, y, label);
}

pub fn hide_action() {
    hide_slot(SLOT_ACTION);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rows_cover_card_inside_corners() {
        let rows = rounded_rect_rows(100, 26, 8);
        assert!(rows.len() >= 17);
        let mid = rows.iter().find(|r| r.height == (26 - 16) as u16).expect("middle band");
        assert_eq!((mid.x, mid.width), (0, 100));
        // Top and bottom rows are inset (rounded), full-width rows only exist in the middle.
        assert!(rows.iter().filter(|r| r.y == 0).all(|r| r.x > 0 && r.width < 100));
        assert!(rows.iter().filter(|r| r.y == 25).all(|r| r.x > 0 && r.width < 100));
    }

    #[test]
    fn layout_grows_with_label_length() {
        let short = compute_layout("确定");
        let long = compute_layout("正在浏览网页并提取页面内容");
        assert!(short.h == 26 && long.h == 26);
        assert!(long.w > short.w);
        assert_eq!(short.text_x, 8 + 12 + 6);
    }
}
