#![cfg_attr(not(windows), allow(dead_code))]
//! 0.7.34: ego-style window aura for the Agent task window ("ego 还有特效，RM 太素了").
//!
//! What it draws (from the user's ego recording, frame by frame): a soft **blue fog glow
//! hugging the inside of the four window edges** — thickest and brightest at the bottom,
//! thinner on the left/right, faint on top — with 2–3 **undulating bright arcs** (aurora /
//! water bands) sliding slowly along the bottom and side edges and breathing in and out.
//! The middle of the page stays fully clear (alpha 0) so text keeps its contrast; a thin
//! light rim sits on the window border itself.
//!
//! How: one top-level **layered popup** (`WS_POPUP` + `WS_EX_LAYERED | WS_EX_TRANSPARENT |
//! WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`) painted through `UpdateLayeredWindow` (per-pixel
//! alpha). It is click-through three ways (`WS_EX_TRANSPARENT`, `WM_NCHITTEST ->
//! HTTRANSPARENT`, and its class is not in `shield::PAGE_CLASSES`), never activates, never
//! shows in the taskbar / Alt-Tab, and is **not** topmost: it is kept directly above its
//! Agent window (`SetWindowPos(hwnd, owner, ..)`), so the user's own main window covers it
//! like any other window instead of having a ghost glow painted over it. The top-level
//! hint / action bubbles are `HWND_TOPMOST`, so they always sit above the aura.
//!
//! The pill task bar (`pill.rs`) is a *child* of the Agent window and therefore sits below
//! a top-level aura; the aura cuts a feathered hole over the pill's rect so the capsule is
//! never tinted and stays clickable (the aura is click-through anyway).
//!
//! Cost control: the effect is pre-rendered into `FRAMES + 1` **alpha-only** maps (1 byte
//! per pixel, at a downscaled resolution capped at 960×720) once per window size; a state
//! change only rebuilds a 256-entry colour LUT. Each animation tick resamples one alpha map
//! into a 32-bit DIB and calls `UpdateLayeredWindow` (~2–4 ms for a 1180×860 window). One
//! loop of 8 frames carries one wave cycle and two breath cycles: Busy ticks at 450 ms
//! (3.6 s wave / 1.8 s breath), NeedsUser at 350 ms (1.4 s breath). Static states (Taken /
//! Stopped / Completed) never repaint at all — only the 60 ms follow tick keeps the aura
//! glued to its window. UI thread only.

/// Appearance of the aura for one control state (pure; unit-tested on every platform).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AuraStyle {
    /// Fog colour, 0xRRGGBB.
    pub base: u32,
    /// Bright arc colour, 0xRRGGBB.
    pub hi: u32,
    /// Fog alpha at the window edge, 0..=255 (the bright arcs can add on top).
    pub peak: u8,
    /// Animation loop period in ms (one wave cycle, two breaths); 0 = static.
    pub period_ms: u32,
}

/// Frames in one animation loop (wave phase 0..1 with the breath envelope baked in).
pub const FRAMES: usize = 8;
/// Index of the static frame (breath = 1, wave phase 0) used by non-animated states.
pub const STATIC_FRAME: usize = FRAMES;

pub const COLOR_BUSY: u32 = 0x4C9AFF;
pub const COLOR_TAKEN: u32 = 0x7C8CF8;
pub const COLOR_NEEDS: u32 = 0xFDD663;
pub const COLOR_STOPPED: u32 = 0xF28B82;
pub const COLOR_COMPLETED: u32 = 0x81C995;

/// Aura appearance for a task mode (the same 1..5 numbering as `task_mode` in `main.rs`):
///   1 Busy       blue, breathing + flowing (3.6 s loop, 1.8 s breath)
///   2 Stopped    red, static
///   3 Taken      dim cold grey-blue, static (never competes with the user)
///   4 Completed  green, static (shown for the completion flash, then hidden)
///   5 NeedsUser  amber, slow breath (2.8 s loop, 1.4 s breath)
/// Anything else (no task) → `None` (the aura is hidden).
pub fn style_for_mode(mode: u8) -> Option<AuraStyle> {
    match mode {
        1 => Some(AuraStyle { base: COLOR_BUSY, hi: 0x8CBEFF, peak: 150, period_ms: 3600 }),
        2 => Some(AuraStyle { base: COLOR_STOPPED, hi: 0xFFB6AE, peak: 118, period_ms: 0 }),
        3 => Some(AuraStyle { base: COLOR_TAKEN, hi: 0x9AA6FF, peak: 92, period_ms: 0 }),
        4 => Some(AuraStyle { base: COLOR_COMPLETED, hi: 0xB0E6C0, peak: 126, period_ms: 0 }),
        5 => Some(AuraStyle { base: COLOR_NEEDS, hi: 0xFFE9A6, peak: 138, period_ms: 2800 }),
        _ => None,
    }
}

/// True when the style animates (a wave/breath loop has to be ticked).
pub fn is_animated(style: &AuraStyle) -> bool {
    style.period_ms > 0
}

/// Extra window pixels around the page content rect (the light outer rim).
pub const PAD: i32 = 4;
/// Alpha maps are generated at most this large and resampled to the window each tick.
pub const MAX_GEN_W: i32 = 960;
pub const MAX_GEN_H: i32 = 720;

/// Gaussian falloff LUT: `LUT[i] = 255 * exp(-(i/64)^2)` — index = `|d| * 64 / width`.
fn gauss() -> &'static [u8; 256] {
    static LUT: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0u8; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let x = i as f32 / 64.0;
            *slot = (255.0 * (-x * x).exp()).round().clamp(0.0, 255.0) as u8;
        }
        t
    })
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Render the alpha maps for a window of `win_w x win_h` physical px at `gen_w x gen_h`.
/// Every frame is the same picture with the wave phase and the breath envelope advanced.
fn generate(
    gen_w: i32,
    gen_h: i32,
    win_w: i32,
    win_h: i32,
    scale: f32,
) -> Vec<Vec<u8>> {
    let gw = gen_w.max(1) as usize;
    let gh = gen_h.max(1) as usize;
    let gauss = gauss();
    let sx = win_w as f32 / gw as f32;
    let sy = win_h as f32 / gh as f32;
    let pad = PAD as f32;
    let cl = pad;
    let ct = pad;
    let cr = (win_w - PAD) as f32;
    let cb = (win_h - PAD) as f32;
    let cw = (cr - cl).max(1.0);
    let ch = (cb - ct).max(1.0);

    // Fog thickness per edge (physical px, DPI-scaled), clamped to the content box.
    let b_thick = (215.0 * scale).min(ch * 0.6);
    let s_thick = (150.0 * scale).min(cw * 0.35);
    let t_thick = (80.0 * scale).min(ch * 0.3);

    // Bottom arcs (3) and side arcs (1 per side).
    const NB: usize = 3;
    let lam = [0.62 * cw, 0.44 * cw, 0.85 * cw];
    let amp = [44.0 * scale, 28.0 * scale, 62.0 * scale];
    let off = [56.0 * scale, 106.0 * scale, 148.0 * scale];
    let wid = [
        (34.0 * scale).max(6.0),
        (26.0 * scale).max(5.0),
        (44.0 * scale).max(7.0),
    ];
    let wgt = [0.62f32, 0.50, 0.42];
    let phs = [0.0f32, 2.1, 4.2];
    let side_lam = 0.55 * ch;
    let side_amp = 34.0 * scale;
    let side_off = 46.0 * scale;
    let side_wid = (30.0 * scale).max(6.0);

    // How far the effect can reach from each edge (interior early-out).
    let reach_b = (off[2] + amp[2] + wid[2] * 2.5).max(b_thick);
    let reach_s = (side_off + side_amp + side_wid * 2.5).max(s_thick);
    let reach_t = t_thick;

    let bw_g: [f32; NB] = [
        (wid[0] / sy).max(1.0),
        (wid[1] / sy).max(1.0),
        (wid[2] / sy).max(1.0),
    ];
    let sw_g = (side_wid / sx).max(1.0);
    let two_pi = std::f32::consts::PI * 2.0;

    let mut frames = Vec::with_capacity(FRAMES + 1);
    for k in 0..=FRAMES {
        let (breath, phase) = if k == STATIC_FRAME {
            (1.0f32, 0.0f32)
        } else {
            let t = k as f32 / FRAMES as f32;
            let s = 0.5 - 0.5 * (two_pi * 2.0 * t).cos(); // two breaths per loop
            (0.45 + (0.92 - 0.45) * s, two_pi * t)
        };
        // Per-column arc centres (generated rows) for the bottom arcs.
        let mut yc = vec![[0i32; NB]; gw];
        for (gx, slot) in yc.iter_mut().enumerate() {
            let wx = (gx as f32 + 0.5) * sx;
            for j in 0..NB {
                let v = cb - off[j]
                    - amp[j] * (two_pi * (wx - cl) / lam[j] + phase + phs[j]).sin();
                slot[j] = ((v / sy) - 0.5).round() as i32;
            }
        }
        // Per-row arc centres (generated columns) for the left / right arcs.
        let mut xl = vec![0i32; gh];
        let mut xr = vec![0i32; gh];
        for (gy, (l, r)) in xl.iter_mut().zip(xr.iter_mut()).enumerate() {
            let wy = (gy as f32 + 0.5) * sy;
            let s = (two_pi * (wy - ct) / side_lam + phase * 0.8).sin();
            *l = (((cl + side_off + side_amp * s) / sx) - 0.5).round() as i32;
            *r = (((cr - side_off - side_amp * s) / sx) - 0.5).round() as i32;
        }
        let mut frame = vec![0u8; gw * gh];
        for gy in 0..gh {
            let wy = (gy as f32 + 0.5) * sy;
            let row = gy * gw;
            for gx in 0..gw {
                let wx = (gx as f32 + 0.5) * sx;
                let inside = wx >= cl && wx <= cr && wy >= ct && wy <= cb;
                let mut a;
                if inside {
                    let db = cb - wy;
                    let dl = wx - cl;
                    let dr = cr - wx;
                    let dt = wy - ct;
                    if db > reach_b && dl > reach_s && dr > reach_s && dt > reach_t {
                        continue; // centre of the page: fully clear
                    }
                    let fb = smooth(1.0 - db / b_thick);
                    let fl = smooth(1.0 - dl / s_thick) * 0.66;
                    let fr = smooth(1.0 - dr / s_thick) * 0.66;
                    let ft = smooth(1.0 - dt / t_thick) * 0.30;
                    a = fb.max(fl).max(fr).max(ft);
                } else {
                    // Outer rim: thin light line on the window border, fading outward.
                    let d = if wx < cl {
                        (cl - wx) / pad
                    } else if wx > cr {
                        (wx - cr) / pad
                    } else if wy < ct {
                        (ct - wy) / pad
                    } else {
                        (wy - cb) / pad
                    };
                    a = 0.30 * (1.0 - d).clamp(0.0, 1.0);
                }
                // Bright arcs (screen-blended over the fog).
                let mut band = 0.0f32;
                if inside {
                    let gyi = gy as i32;
                    for j in 0..NB {
                        let d = (gyi - yc[gx][j]).abs() as f32;
                        let idx = ((d * 64.0 / bw_g[j]) as usize).min(255);
                        let v = gauss[idx] as f32 / 255.0 * wgt[j];
                        if v > band {
                            band = v;
                        }
                    }
                    for xc in [xl[gy], xr[gy]] {
                        let d = (gx as i32 - xc).abs() as f32;
                        let idx = ((d * 64.0 / sw_g) as usize).min(255);
                        let v = gauss[idx] as f32 / 255.0 * 0.55;
                        if v > band {
                            band = v;
                        }
                    }
                }
                a = 1.0 - (1.0 - a) * (1.0 - band);
                let v = (a * breath * 255.0).round().clamp(0.0, 255.0) as u8;
                frame[row + gx] = v;
            }
        }
        frames.push(frame);
    }
    frames
}

/// Colour LUT for a style: alpha byte → premultiplied BGRA pixel (colour ramps from the
/// fog colour toward the bright arc colour as the alpha grows).
fn build_lut(style: &AuraStyle) -> [u32; 256] {
    let mut lut = [0u32; 256];
    let br = ((style.base >> 16) & 0xFF) as f32;
    let bg = ((style.base >> 8) & 0xFF) as f32;
    let bb = (style.base & 0xFF) as f32;
    let hr = ((style.hi >> 16) & 0xFF) as f32;
    let hg = ((style.hi >> 8) & 0xFF) as f32;
    let hb = (style.hi & 0xFF) as f32;
    let peak = style.peak as f32 / 255.0;
    for (a, slot) in lut.iter_mut().enumerate() {
        let t = a as f32 / 255.0;
        let af = (t * peak).clamp(0.0, 1.0);
        let r = (br + (hr - br) * t) * af;
        let g = (bg + (hg - bg) * t) * af;
        let b = (bb + (hb - bb) * t) * af;
        let ai = (af * 255.0).round() as u32;
        *slot = (ai << 24)
            | ((r.round() as u32) << 16)
            | ((g.round() as u32) << 8)
            | (b.round() as u32);
    }
    lut
}

fn downscale(w: i32, h: i32) -> i32 {
    let mut d = 1;
    while (w / d) > MAX_GEN_W || (h / d) > MAX_GEN_H {
        d += 1;
    }
    d
}

#[cfg(not(windows))]
pub fn sync(_owner: isize, _content: (i32, i32, i32, i32), _style: AuraStyle) {}
#[cfg(not(windows))]
pub fn hide() {}
#[cfg(not(windows))]
pub fn detach(_owner: isize) {}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        DIB_RGB_COLORS, HBITMAP, HDC,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, GetClientRect, IsIconic, IsWindowVisible, KillTimer,
        RegisterClassExW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        UpdateLayeredWindow, GWLP_HWNDPARENT, HTTRANSPARENT, SWP_NOACTIVATE, SW_HIDE, SW_SHOWNA,
        ULW_ALPHA, WM_NCHITTEST, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const CLASS_NAME: &str = "RmbAuraWindow";
    /// Follow / animation tick (ms). Also the resolution of the position tracking.
    const TICK_MS: u32 = 60;
    /// Wait this long after a resize before regenerating the alpha maps (a drag stays cheap:
    /// the existing maps are stretched in the meantime).
    const REGEN_DELAY_MS: u64 = 180;
    const TIMER_ID: usize = 1;

    struct Aura {
        hwnd: HWND,
        owner: HWND,
        visible: bool,
        style: AuraStyle,
        /// Page content rect relative to the owner's client area (physical px), so the follow
        /// tick only needs `GetClientRect` + `ClientToScreen` (no CEF calls).
        inset: (i32, i32, i32, i32),
        dpi: u32,
        /// Window screen rect as last placed (physical px).
        placed: (i32, i32, i32, i32),
        /// Generated alpha maps (FRAMES + 1 entries, gen_w * gen_h bytes each).
        frames: Vec<Vec<u8>>,
        gen_w: i32,
        gen_h: i32,
        /// Size the frames were generated for (window px); 0 = none yet.
        gen_for: (i32, i32),
        /// Resize debounce: regenerate when the size has been stable until this timestamp.
        regen_at: Option<u64>,
        /// Destination DIB (window px) and its 32-bit premultiplied BGRA pixels.
        dib: HBITMAP,
        dib_dc: HDC,
        /// Bitmap that was selected into `dib_dc` before ours (restored before deleting).
        dib_prev: windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
        dib_bits: *mut u32,
        dib_w: i32,
        dib_h: i32,
        /// Dest→source index maps (window px → generated px).
        xmap: Vec<u32>,
        ymap: Vec<u32>,
        /// Colour LUT for the current style: alpha (0..255) → premultiplied BGRA pixel.
        lut: [u32; 256],
        lut_style: Option<AuraStyle>,
        timer_on: bool,
        anim_start: u64,
        frame: usize,
    }

    // Only touched on the UI thread (Mutex for the thread-local-free static like `pill.rs`).
    unsafe impl Send for Aura {}

    static AURA: Mutex<Option<Aura>> = Mutex::new(None);

    fn now_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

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

    /// Dest→source index maps (window px → generated px) for the current sizes.
    fn rebuild_maps(a: &mut Aura) {
        let gw = a.gen_w.max(1) as u32;
        let gh = a.gen_h.max(1) as u32;
        let dw = a.dib_w.max(1) as i64;
        let dh = a.dib_h.max(1) as i64;
        a.xmap = (0..a.dib_w.max(0))
            .map(|x| (((x as i64 * gw as i64) / dw) as u32).min(gw - 1))
            .collect();
        a.ymap = (0..a.dib_h.max(0))
            .map(|y| (((y as i64 * gh as i64) / dh) as u32).min(gh - 1))
            .collect();
    }

    /// (Re)allocate the destination DIB for a window of `w x h`.
    unsafe fn resize_dib(a: &mut Aura, w: i32, h: i32) {
        if a.dib_w == w && a.dib_h == h && !a.dib.is_null() {
            return;
        }
        if !a.dib.is_null() {
            // Put the previous bitmap back first: DeleteObject fails on a selected bitmap.
            if !a.dib_dc.is_null() {
                SelectObject(a.dib_dc, a.dib_prev);
            }
            DeleteObject(a.dib);
            DeleteDC(a.dib_dc);
            a.dib = std::ptr::null_mut();
            a.dib_dc = std::ptr::null_mut();
            a.dib_prev = std::ptr::null_mut();
            a.dib_bits = std::ptr::null_mut();
        }
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() || dc.is_null() {
            if !dc.is_null() {
                DeleteDC(dc);
            }
            return;
        }
        a.dib_prev = SelectObject(dc, bmp);
        a.dib = bmp;
        a.dib_dc = dc;
        a.dib_bits = bits as *mut u32;
        a.dib_w = w;
        a.dib_h = h;
        rebuild_maps(a);
    }

    /// Regenerate the alpha maps for a window of `w x h` (content = window minus `PAD`).
    fn regenerate(a: &mut Aura, w: i32, h: i32, dpi: u32) {
        let d = downscale(w, h);
        a.gen_w = (w / d).max(1);
        a.gen_h = (h / d).max(1);
        a.frames = generate(a.gen_w, a.gen_h, w, h, dpi as f32 / 96.0);
        a.gen_for = (w, h);
        a.regen_at = None;
        rebuild_maps(a);
    }

    /// Paint one alpha frame into the DIB (plus the pill cut-out) and push it to the window.
    unsafe fn composite(a: &mut Aura) {
        let w = a.dib_w as usize;
        let h = a.dib_h as usize;
        if w == 0 || h == 0 || a.dib_bits.is_null() || a.frames.is_empty() {
            return;
        }
        let idx = a.frame.min(a.frames.len() - 1);
        let gw = a.gen_w as usize;
        let frames = &a.frames;
        let frame = &frames[idx];
        let lut = &a.lut;
        let xmap = &a.xmap;
        let ymap = &a.ymap;
        let dst = std::slice::from_raw_parts_mut(a.dib_bits, w * h);
        for dy in 0..h {
            let srow = &frame[(ymap[dy] as usize) * gw..][..gw];
            let drow = &mut dst[dy * w..][..w];
            for dx in 0..w {
                drow[dx] = lut[srow[xmap[dx] as usize] as usize];
            }
        }
        // Cut the pill task bar out of the glow (feathered), so the capsule keeps its own
        // colours and stays clickable through the transparent hole.
        if let Some((px, py, pw, ph)) = crate::pill::screen_rect() {
            let fe = ((10.0 * (a.dpi as f32 / 96.0)).round() as i32).max(1);
            let x0 = px - a.placed.0;
            let y0 = py - a.placed.1;
            let (x1, y1) = (x0 + pw, y0 + ph);
            let dx0 = (x0 - fe).clamp(0, a.dib_w) as usize;
            let dx1 = (x1 + fe).clamp(0, a.dib_w) as usize;
            let dy0 = (y0 - fe).clamp(0, a.dib_h) as usize;
            let dy1 = (y1 + fe).clamp(0, a.dib_h) as usize;
            for dy in dy0..dy1 {
                let dyo = if (dy as i32) < y0 {
                    y0 - dy as i32
                } else if (dy as i32) >= y1 {
                    dy as i32 - y1 + 1
                } else {
                    0
                };
                let srow = &frame[(ymap[dy] as usize) * gw..][..gw];
                for dx in dx0..dx1 {
                    let dxo = if (dx as i32) < x0 {
                        x0 - dx as i32
                    } else if (dx as i32) >= x1 {
                        dx as i32 - x1 + 1
                    } else {
                        0
                    };
                    let d = dxo.max(dyo);
                    let f = (d as f32 / fe as f32).clamp(0.0, 1.0);
                    let sa = srow[xmap[dx] as usize] as f32;
                    dst[dy * w + dx] = lut[(sa * f) as usize];
                }
            }
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let src = POINT { x: 0, y: 0 };
        UpdateLayeredWindow(
            a.hwnd,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            a.dib_dc,
            &src,
            0,
            &blend,
            ULW_ALPHA,
        );
    }

    fn ensure_window() -> bool {
        if AURA.lock().unwrap().is_some() {
            return true;
        }
        if !class_registered() {
            return false;
        }
        unsafe {
            let name = wide(CLASS_NAME);
            let title = wide("");
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
                name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return false;
            }
            *AURA.lock().unwrap() = Some(Aura {
                hwnd,
                owner: std::ptr::null_mut(),
                visible: false,
                style: AuraStyle { base: COLOR_BUSY, hi: COLOR_BUSY, peak: 120, period_ms: 0 },
                inset: (0, 0, 0, 0),
                dpi: 96,
                placed: (0, 0, 0, 0),
                frames: Vec::new(),
                gen_w: 0,
                gen_h: 0,
                gen_for: (0, 0),
                regen_at: None,
                dib: std::ptr::null_mut(),
                dib_dc: std::ptr::null_mut(),
                dib_prev: std::ptr::null_mut(),
                dib_bits: std::ptr::null_mut(),
                dib_w: 0,
                dib_h: 0,
                xmap: Vec::new(),
                ymap: Vec::new(),
                lut: build_lut(&AuraStyle {
                    base: COLOR_BUSY,
                    hi: 0x8CBEFF,
                    peak: 150,
                    period_ms: 3600,
                }),
                lut_style: None,
                timer_on: false,
                anim_start: now_ms(),
                frame: 0,
            });
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        true
    }

    /// Content rect (physical screen px) from the owner's current client geometry + the
    /// insets captured in `sync` (no CEF calls, so the follow tick stays cheap).
    unsafe fn content_now(owner: HWND, inset: (i32, i32, i32, i32)) -> Option<(i32, i32, i32, i32)> {
        let mut cr = RECT::default();
        if GetClientRect(owner, &mut cr) == 0 {
            return None;
        }
        let cw = cr.right - cr.left;
        let chh = cr.bottom - cr.top;
        if cw <= 0 || chh <= 0 {
            return None;
        }
        let mut origin = POINT::default();
        if ClientToScreen(owner, &mut origin) == 0 {
            return None;
        }
        let (il, it, ir, ib) = inset;
        let x = origin.x + il;
        let y = origin.y + it;
        let w = cw - il - ir;
        let h = chh - it - ib;
        if w <= 0 || h <= 0 {
            return None;
        }
        Some((x, y, w, h))
    }

    /// Place the aura window directly above its Agent window, resizing the DIB when needed.
    unsafe fn place(a: &mut Aura, content: (i32, i32, i32, i32)) -> bool {
        let (cx, cy, cw, ch) = content;
        let w = cw + 2 * PAD;
        let h = ch + 2 * PAD;
        let (x, y) = (cx - PAD, cy - PAD);
        let changed = a.placed != (x, y, w, h);
        if changed {
            a.placed = (x, y, w, h);
            SetWindowPos(a.hwnd, a.owner, x, y, w, h, SWP_NOACTIVATE);
            if a.gen_for != (w, h) {
                a.regen_at = Some(now_ms() + REGEN_DELAY_MS);
            }
            resize_dib(a, w, h);
            if a.frames.is_empty() {
                regenerate(a, w, h, a.dpi);
            }
        }
        changed
    }

    /// Show / restyle / reposition the aura over the Agent window `owner`, whose page
    /// content rect is `content` (physical screen px). UI thread only.
    pub fn sync(owner: isize, content: (i32, i32, i32, i32), style: AuraStyle) {
        let owner = owner as HWND;
        if owner.is_null() || !ensure_window() {
            return;
        }
        let mut guard = AURA.lock().unwrap();
        let Some(a) = guard.as_mut() else {
            return;
        };
        unsafe {
            let mut dpi = GetDpiForWindow(owner);
            if dpi == 0 {
                dpi = 96;
            }
            // Inset of the page content inside the owner's client area.
            let mut cr = RECT::default();
            let mut origin = POINT::default();
            if GetClientRect(owner, &mut cr) == 0 || ClientToScreen(owner, &mut origin) == 0 {
                return;
            }
            let cw = cr.right - cr.left;
            let chh = cr.bottom - cr.top;
            let inset = (
                content.0 - origin.x,
                content.1 - origin.y,
                (origin.x + cw) - (content.0 + content.2),
                (origin.y + chh) - (content.1 + content.3),
            );
            let owner_changed = a.owner != owner;
            a.owner = owner;
            a.inset = inset;
            if a.dpi != dpi {
                a.dpi = dpi;
                a.gen_for = (0, 0); // thickness is DPI-scaled: re-render
            }
            let style_changed = a.style != style || a.lut_style != Some(style);
            a.style = style;
            if a.lut_style != Some(style) {
                a.lut = build_lut(&style);
                a.lut_style = Some(style);
            }
            if owner_changed {
                // Owned popup: hides with its Agent window, never a taskbar entry.
                SetWindowLongPtrW(a.hwnd, GWLP_HWNDPARENT, owner as isize);
                a.anim_start = now_ms();
            }
            let moved = place(a, content);
            let mut repaint = style_changed || moved;
            if a.gen_for != (a.placed.2, a.placed.3) {
                regenerate(a, a.placed.2, a.placed.3, a.dpi);
                repaint = true;
            }
            if a.visible {
                if repaint {
                    composite(a);
                }
            } else {
                a.visible = true;
                a.frame = if is_animated(&style) { 0 } else { STATIC_FRAME };
                a.anim_start = now_ms();
                ShowWindow(a.hwnd, SW_SHOWNA);
                SetWindowPos(
                    a.hwnd,
                    owner,
                    a.placed.0,
                    a.placed.1,
                    a.placed.2,
                    a.placed.3,
                    SWP_NOACTIVATE,
                );
                composite(a);
            }
            if !a.timer_on {
                a.timer_on = true;
                SetTimer(a.hwnd, TIMER_ID, TICK_MS, None);
            }
        }
    }

    /// Hide the aura (no-op when already hidden or never created). UI thread only.
    pub fn hide() {
        let hwnd = {
            let mut guard = AURA.lock().unwrap();
            match guard.as_mut() {
                Some(a) if a.visible => {
                    a.visible = false;
                    if a.timer_on {
                        a.timer_on = false;
                        unsafe {
                            KillTimer(a.hwnd, TIMER_ID);
                        }
                    }
                    Some(a.hwnd)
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

    /// Unbind when the Agent window `owner` is being destroyed. UI thread only.
    pub fn detach(owner: isize) {
        let owner = owner as HWND;
        if owner.is_null() {
            return;
        }
        let mine = AURA
            .lock()
            .unwrap()
            .as_ref()
            .map(|a| a.owner == owner)
            .unwrap_or(false);
        if mine {
            hide();
            if let Some(a) = AURA.lock().unwrap().as_mut() {
                a.owner = std::ptr::null_mut();
            }
        }
    }

    /// Follow tick: keep the aura glued to the Agent window and advance the animation.
    unsafe fn tick(hwnd: HWND) {
        let mut guard = AURA.lock().unwrap();
        let Some(a) = guard.as_mut() else {
            return;
        };
        if a.hwnd != hwnd || !a.visible || a.owner.is_null() {
            return;
        }
        // Minimised / hidden Agent window: hide with it (it comes back on restore).
        if IsIconic(a.owner) != 0 || IsWindowVisible(a.owner) == 0 {
            let _ = ShowWindow(a.hwnd, SW_HIDE);
            a.visible = false;
            a.timer_on = false;
            KillTimer(a.hwnd, TIMER_ID);
            return;
        }
        if let Some(content) = content_now(a.owner, a.inset) {
            let moved = place(a, content);
            let now = now_ms();
            let want_regen = a
                .regen_at
                .map(|t| now >= t && a.gen_for != (a.placed.2, a.placed.3))
                .unwrap_or(false);
            if want_regen {
                regenerate(a, a.placed.2, a.placed.3, a.dpi);
                composite(a);
            } else if moved {
                composite(a);
            }
        }
        if is_animated(&a.style) && a.style.period_ms > 0 {
            let period = a.style.period_ms as u64;
            let elapsed = now_ms().saturating_sub(a.anim_start) % period;
            let idx = ((elapsed * FRAMES as u64) / period) as usize;
            let idx = idx.min(FRAMES - 1);
            if idx != a.frame {
                a.frame = idx;
                composite(a);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_TIMER => {
                if wparam == TIMER_ID {
                    tick(hwnd);
                }
                0
            }
            // Never take a click: the layered + transparent style already skips us, this is
            // the second line of defence (same thread as the pill, which must stay clickable).
            WM_NCHITTEST => HTTRANSPARENT as LRESULT,
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// Debug helper (`/control/dev/aura`, RMB_DEBUG_UI=1): current placement + state.
    pub fn debug_state() -> Option<(i32, i32, i32, i32, bool, u32, usize, i32, i32)> {
        let guard = AURA.lock().unwrap();
        let a = guard.as_ref()?;
        Some((
            a.placed.0,
            a.placed.1,
            a.placed.2,
            a.placed.3,
            a.visible,
            a.style.period_ms,
            a.frame,
            a.gen_w,
            a.gen_h,
        ))
    }
}

#[cfg(windows)]
pub use win::{debug_state, detach, hide, sync};

#[cfg(test)]
mod tests {
    use super::*;

    /// Render one window (800x600 physical, content 792x592) at half resolution and return
    /// the frames + their geometry.
    fn render() -> (Vec<Vec<u8>>, usize, usize, usize) {
        let (w, h) = (800, 600);
        let d = downscale(w, h);
        let (gw, gh) = (w / d, h / d);
        let frames = generate(gw, gh, w, h, 1.0);
        (frames, gw as usize, gh as usize, d as usize)
    }

    #[test]
    fn aura_frames_hug_the_edges_and_keep_the_centre_clear() {
        let (frames, gw, gh, _) = render();
        assert_eq!(frames.len(), FRAMES + 1);
        let f = &frames[STATIC_FRAME];
        let at = |x: usize, y: usize| f[y * gw + x] as u32;
        // Centre of the page stays clear (text keeps its contrast): only the faint tail of
        // the topmost arc reaches the middle (~1 % alpha).
        assert!(at(gw / 2, gh / 2) <= 6, "centre not clear: {}", at(gw / 2, gh / 2));
        assert_eq!(at(gw / 2, gh / 3), 0);
        // The bottom edge is the brightest band, the sides are next, the top is faint.
        let bottom = at(gw / 2, gh - 6);
        let left = at(6, gh / 2);
        let top = at(gw / 2, 6);
        assert!(bottom > 80, "bottom glow too weak: {bottom}");
        assert!(left > 20 && left < bottom, "left {left} vs bottom {bottom}");
        assert!(top > 0 && top < left, "top {top} vs left {left}");
        // The outer rim (outside the content, inside PAD) is only a light line.
        assert!(at(0, gh / 2) < left);
    }

    #[test]
    fn aura_frames_actually_animate_and_breathe() {
        let (frames, gw, gh, _) = render();
        let bottom_row = |f: &Vec<u8>| -> Vec<u8> { f[(gh - 8) * gw..(gh - 8) * gw + gw].to_vec() };
        // The wave moves: consecutive frames differ along the bottom edge.
        assert_ne!(bottom_row(&frames[0]), bottom_row(&frames[2]));
        assert_ne!(bottom_row(&frames[2]), bottom_row(&frames[4]));
        // The breath changes overall brightness (0.45 .. 0.92 of the peak).
        let peak = |f: &Vec<u8>| *f.iter().max().unwrap();
        let peaks: Vec<u8> = (0..FRAMES).map(|k| peak(&frames[k])).collect();
        let lo = *peaks.iter().min().unwrap();
        let hi = *peaks.iter().max().unwrap();
        assert!(hi as u32 > lo as u32 + 40, "breath too flat: {peaks:?}");
        // The static frame is at full breath (never dimmer than the loop's brightest).
        assert!(peak(&frames[STATIC_FRAME]) >= hi);
        // One full loop carries one wave cycle and two breaths: frame 0 is the dimmest
        // (breath 0.45), frame 2 the brightest (0.92).
        assert_eq!(lo, peak(&frames[0]));
        assert_eq!(hi, peak(&frames[2]));
    }

    #[test]
    fn aura_lut_is_premultiplied_and_transparent_at_zero() {
        let style = style_for_mode(1).unwrap();
        let lut = build_lut(&style);
        assert_eq!(lut[0], 0);
        // Highest alpha pixel: alpha ~= peak, and premultiplied colour <= alpha.
        let top = lut[255];
        let a = top >> 24;
        assert!((a as i32 - style.peak as i32).abs() <= 2, "alpha {a} vs peak {}", style.peak);
        for ch in [(top >> 16) & 0xFF, (top >> 8) & 0xFF, top & 0xFF] {
            assert!(ch <= a);
        }
    }

    #[test]
    fn aura_styles_match_the_five_states() {
        let busy = style_for_mode(1).unwrap();
        let stopped = style_for_mode(2).unwrap();
        let taken = style_for_mode(3).unwrap();
        let done = style_for_mode(4).unwrap();
        let needs = style_for_mode(5).unwrap();
        assert_eq!(busy.base, COLOR_BUSY);
        assert_eq!(stopped.base, COLOR_STOPPED);
        assert_eq!(taken.base, COLOR_TAKEN);
        assert_eq!(done.base, COLOR_COMPLETED);
        assert_eq!(needs.base, COLOR_NEEDS);
        assert!(is_animated(&busy) && is_animated(&needs));
        assert!(!is_animated(&taken) && !is_animated(&stopped) && !is_animated(&done));
        assert!(taken.peak < busy.peak);
        assert!(style_for_mode(0).is_none());
        assert!(style_for_mode(9).is_none());
    }
}
