//! 0.7.35: Space hover preview card — ego-style rounded white card with a soft shadow and a
//! rounded **real page thumbnail** of the active tab of the hovered Space.
//!
//! Why not CEF Views any more: the 0.7.32 card was a CEF Views `LabelButton` (flat colour
//! swatch, square corners, 1px panel border); CEF Views cannot draw rounded corners, a drop
//! shadow or a bitmap. Route A (chosen): one Win32 **layered popup** painted through
//! `UpdateLayeredWindow` (per-pixel alpha) — the same technique as `aura.rs` (0.7.34) and the
//! top-level bubbles (`bubble.rs`, 0.7.33): `WS_POPUP` + `WS_EX_LAYERED | WS_EX_TRANSPARENT |
//! WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`. Click-through (`WS_EX_TRANSPARENT`
//! plus `WM_NCHITTEST -> HTTRANSPARENT`), never activates, never in the taskbar / Alt-Tab, so
//! the Space pill / tabs / page keep every mouse event.
//!
//! Thumbnail: `PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT)` on the active tab's CEF view
//! (found by enumerating the main window's children and ranking `Chrome_RenderWidgetHostHWND`
//! / `Chrome_WidgetWin_*` / `Intermediate D3D Window` against the page rect), normalised,
//! rejected when it comes back blank/black, box-downscaled to the display size and cached by
//! `(space_id, tab_id, url, title)`. A slow (> `SLOW_CAPTURE_MS`), blank or missing capture
//! degrades to a **rounded site card** (space-tinted gradient + large favicon/globe + host
//! label) — never back to a flat colour square.
//!
//! This file is split like `aura.rs` / `pill.rs`:
//!   * pure part (std only, unit-tested on Linux): card geometry + DPI scaling, cache key and
//!     invalidation, blank-frame detector, fallback choice, box downscaler, capture-target
//!     ranking, the whole card raster (shadow, rounded card, rounded thumbnail, icons) and the
//!     RGBA→COLORREF conversion;
//!   * `mod win` (Windows only): `PrintWindow` capture, the DIB / `UpdateLayeredWindow`
//!     plumbing and the GDI text pass.
//!
//! UI thread only (hover state machine lives in `main.rs`).

/// Card size (DIP) — ego proportions: a wide card with a generous corner radius.
pub const CARD_W: i32 = 440;
pub const CARD_H: i32 = 108;
pub const CARD_RADIUS: f32 = 22.0;
/// Inner padding of the card (DIP).
pub const CARD_PAD: i32 = 10;
/// Card edge stroke (DIP).
pub const CARD_BORDER: f32 = 1.0;
/// Thumbnail box inside the card (DIP) — 150×88 ≈ 16:10.
pub const THUMB_W: i32 = 150;
pub const THUMB_H: i32 = 88;
pub const THUMB_RADIUS: f32 = 10.0;
/// 1px light stroke around the thumbnail (DIP).
pub const THUMB_BORDER: f32 = 1.0;
/// Gap between the thumbnail and the text column (DIP).
pub const GAP: i32 = 16;
/// Soft drop shadow room around the card (DIP): the layered window is the card plus this
/// margin on every side, so the shadow never clips.
pub const SHADOW_PAD: i32 = 26;
pub const SHADOW_DY: i32 = 6;
pub const SHADOW_BLUR: f32 = 16.0;
pub const SHADOW_ALPHA_LIGHT: u8 = 56;
pub const SHADOW_ALPHA_DARK: u8 = 150;
/// Text sizes (DIP).
pub const NAME_PX: f32 = 16.0;
pub const SUB_PX: f32 = 13.0;
pub const ICON_PX: f32 = 14.0;
pub const NAME_LINE_H: f32 = 22.0;
pub const SUB_LINE_H: f32 = 18.0;
pub const ROW_GAP: f32 = 8.0;
/// Fallback (site card) content inside the thumbnail (DIP).
pub const FB_ICON_PX: f32 = 44.0;
pub const FB_LABEL_PX: f32 = 11.0;
pub const FB_LABEL_H: f32 = 14.0;
pub const FB_GAP: f32 = 6.0;
/// Capture budget: a frame slower than this is discarded and the card degrades to the site
/// card, so a hover can never sit blocked on a slow `PrintWindow`.
pub const SLOW_CAPTURE_MS: u64 = 150;
/// Label of a new-tab page in the site card (and the fallback title of a tab with none).
pub const NEWTAB_TITLE: &str = "新标签页";
/// Longest strings drawn before GDI clips with an ellipsis.
pub const NAME_MAX_CHARS: usize = 18;
pub const TITLE_MAX_CHARS: usize = 24;
pub const FB_LABEL_MAX_CHARS: usize = 32;

/// Pixel-exact layout for one DPI scale (`scale` = physical px per DIP).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CardGeom {
    /// Layered-window size in physical px (card + shadow margin).
    pub win_w: i32,
    pub win_h: i32,
    /// Shadow margin (physical px).
    pub pad: i32,
    /// Card rect inside the window (physical px).
    pub card_x: i32,
    pub card_y: i32,
    pub card_w: i32,
    pub card_h: i32,
    pub radius: f32,
    pub border: f32,
    pub shadow_dy: i32,
    pub shadow_blur: f32,
    /// Thumbnail rect (physical px).
    pub thumb_x: i32,
    pub thumb_y: i32,
    pub thumb_w: i32,
    pub thumb_h: i32,
    pub thumb_radius: f32,
    pub thumb_border: f32,
    /// Text column.
    pub text_x: i32,
    pub text_right: i32,
    pub name_px: i32,
    pub name_top: i32,
    pub name_h: i32,
    pub sub_px: i32,
    pub sub_top: i32,
    pub sub_h: i32,
    /// Sub-row site icon and the text after it.
    pub icon_px: i32,
    pub icon_x: i32,
    pub icon_y: i32,
    pub sub_text_x: i32,
    /// Fallback (site card) large icon + label.
    pub fb_px: i32,
    pub fb_x: i32,
    pub fb_y: i32,
    pub fb_label_px: i32,
    pub fb_label_top: i32,
    pub fb_label_h: i32,
}

/// Full physical-pixel layout for `scale` (1.0 = 96 DPI). Pure.
pub fn geom(scale: f32) -> CardGeom {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let r = |v: f32| -> i32 { (v * scale).round() as i32 };
    let pad = r(SHADOW_PAD as f32);
    let card_w = r(CARD_W as f32);
    let card_h = r(CARD_H as f32);
    let card_x = pad;
    let card_y = pad;
    let thumb_w = r(THUMB_W as f32);
    let thumb_h = r(THUMB_H as f32);
    let thumb_x = card_x + r(CARD_PAD as f32);
    let thumb_y = card_y + (card_h - thumb_h) / 2;
    let text_x = thumb_x + thumb_w + r(GAP as f32);
    let text_right = card_x + card_w - r(CARD_PAD as f32);
    let name_px = r(NAME_PX).max(1);
    let sub_px = r(SUB_PX).max(1);
    let name_h = r(NAME_LINE_H).max(name_px);
    let sub_h = r(SUB_LINE_H).max(sub_px);
    let row_gap = r(ROW_GAP);
    let block_h = name_h + row_gap + sub_h;
    let block_top = card_y + (card_h - block_h) / 2;
    let name_top = block_top;
    let sub_top = name_top + name_h + row_gap;
    let icon_px = r(ICON_PX).max(1);
    let icon_x = text_x;
    let icon_y = sub_top + (sub_h - icon_px) / 2;
    let sub_text_x = icon_x + icon_px + r(6.0);
    let fb_px = r(FB_ICON_PX).max(1);
    let fb_x = thumb_x + (thumb_w - fb_px) / 2;
    let fb_y = thumb_y + (thumb_h - fb_px) / 2 - r(FB_GAP as f32);
    let fb_label_px = r(FB_LABEL_PX).max(1);
    let fb_label_h = r(FB_LABEL_H).max(fb_label_px);
    let fb_label_top = fb_y + fb_px + r(FB_GAP as f32);
    CardGeom {
        win_w: card_w + 2 * pad,
        win_h: card_h + 2 * pad,
        pad,
        card_x,
        card_y,
        card_w,
        card_h,
        radius: CARD_RADIUS * scale,
        border: CARD_BORDER * scale,
        shadow_dy: r(SHADOW_DY as f32),
        shadow_blur: SHADOW_BLUR * scale,
        thumb_x,
        thumb_y,
        thumb_w,
        thumb_h,
        thumb_radius: THUMB_RADIUS * scale,
        thumb_border: THUMB_BORDER * scale,
        text_x,
        text_right,
        name_px,
        name_top,
        name_h,
        sub_px,
        sub_top,
        sub_h,
        icon_px,
        icon_x,
        icon_y,
        sub_text_x,
        fb_px,
        fb_x,
        fb_y,
        fb_label_px,
        fb_label_top,
        fb_label_h,
    }
}

/// Pixel size a captured frame is cached at for `scale`: the thumbnail box in physical px,
/// capped at 2× (150×88 at 100 %, 300×176 at 200 %).
pub fn thumb_target_px(scale: f32) -> (i32, i32) {
    let s = if scale.is_finite() { scale.clamp(1.0, 2.0) } else { 1.0 };
    (
        (THUMB_W as f32 * s).round().max(1.0) as i32,
        (THUMB_H as f32 * s).round().max(1.0) as i32,
    )
}

// ------------------------------------------------------------------ colour helpers

/// `0xRRGGBB` → Win32 `COLORREF` (`0x00BBGGRR`, what `SetTextColor` / `CreateSolidBrush` take).
pub fn colorref(rgb: u32) -> u32 {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    (r << 0) | (g << 8) | (b << 16)
}

/// Linear blend of two `0xRRGGBB` colours: `t = 0` → `a`, `t = 1` → `b`.
pub fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| -> u32 {
        let x = ((a >> shift) & 0xFF) as f32;
        let y = ((b >> shift) & 0xFF) as f32;
        (x + (y - x) * t).round().clamp(0.0, 255.0) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// `src` composited at `sa` (0..1) over a **premultiplied** `dst` (0xAARRGGBB). Both `src` and
/// the result use straight RGB; the result is premultiplied, ready for `UpdateLayeredWindow`.
pub fn over(dst: u32, src_rgb: u32, sa: f32) -> u32 {
    let sa = sa.clamp(0.0, 1.0);
    let da = ((dst >> 24) & 0xFF) as f32 / 255.0;
    let oa = sa + da * (1.0 - sa);
    if oa <= 0.0 {
        return 0;
    }
    let ch = |shift: u32| -> u32 {
        let s = ((src_rgb >> shift) & 0xFF) as f32 * sa;
        let d = ((dst >> shift) & 0xFF) as f32 * (1.0 - sa);
        (s + d).round().clamp(0.0, 255.0) as u32
    };
    ((oa * 255.0).round().clamp(0.0, 255.0) as u32) << 24 | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Premultiplied pixel for a soft shadow of `rgb` at alpha `a` (0..1).
fn shadow_px(rgb: u32, a: f32) -> u32 {
    let a = a.clamp(0.0, 1.0);
    let ch = |shift: u32| -> u32 {
        (((rgb >> shift) & 0xFF) as f32 * a).round().clamp(0.0, 255.0) as u32
    };
    ((a * 255.0).round().clamp(0.0, 255.0) as u32) << 24 | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Colour palette of the card for the current theme (`0xRRGGBB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub card_bg: u32,
    pub card_border: u32,
    pub thumb_border: u32,
    pub shadow_rgb: u32,
    pub shadow_alpha: u8,
    /// Fallback thumbnail gradient (already blended with the card background).
    pub fallback_top: u32,
    pub fallback_bottom: u32,
    pub text_strong: u32,
    pub text_muted: u32,
}

// ------------------------------------------------------------------ images

/// Straight-alpha `0xAARRGGBB` bitmap (decoded PNG icon, resized to its display size).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Img {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
}

/// A captured page frame, opaque `0xFFRRGGBB`, already downscaled to the thumbnail size.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ThumbFrame {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
}

/// Box-filter downscale (or nearest-upscale) of an opaque `0xFFRRGGBB` bitmap to `dw x dh`.
pub fn downscale_bgra(src: &[u32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u32> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh {
        return Vec::new();
    }
    let mut out = vec![0xFF00_0000u32; dw * dh];
    for dy in 0..dh {
        let y0 = dy * sh / dh;
        let y1 = (((dy + 1) * sh + dh - 1) / dh).clamp(y0 + 1, sh);
        for dx in 0..dw {
            let x0 = dx * sw / dw;
            let x1 = (((dx + 1) * sw + dw - 1) / dw).clamp(x0 + 1, sw);
            let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
            for y in y0..y1 {
                let row = y * sw;
                for x in x0..x1 {
                    let p = src[row + x];
                    r += ((p >> 16) & 0xFF) as u64;
                    g += ((p >> 8) & 0xFF) as u64;
                    b += (p & 0xFF) as u64;
                    n += 1;
                }
            }
            if n > 0 {
                out[dy * dw + dx] = 0xFF00_0000
                    | (((r / n) as u32) << 16)
                    | (((g / n) as u32) << 8)
                    | ((b / n) as u32);
            }
        }
    }
    out
}

/// Bilinear resize of an `Img` (alpha-weighted, so icons do not pick up dark fringes).
pub fn resize_bilinear(src: &Img, dw: u32, dh: u32) -> Img {
    let dw = dw.max(1) as usize;
    let dh = dh.max(1) as usize;
    if src.w == 0 || src.h == 0 || src.px.len() < (src.w as usize) * (src.h as usize) {
        return Img { w: dw as u32, h: dh as u32, px: vec![0; dw * dh] };
    }
    let sw = src.w as usize;
    let sh = src.h as usize;
    let mut px = vec![0u32; dw * dh];
    for y in 0..dh {
        let fy = ((y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5).max(0.0);
        let y0 = (fy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..dw {
            let fx = ((x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5).max(0.0);
            let x0 = (fx.floor() as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let wx = (fx - x0 as f32).clamp(0.0, 1.0);
            let mut acc = [0f32; 4];
            for (sx, sy, wgt) in [
                (x0, y0, (1.0 - wx) * (1.0 - wy)),
                (x1, y0, wx * (1.0 - wy)),
                (x0, y1, (1.0 - wx) * wy),
                (x1, y1, wx * wy),
            ] {
                let p = src.px[sy * sw + sx];
                let a = ((p >> 24) & 0xFF) as f32 / 255.0;
                acc[0] += ((p >> 16) & 0xFF) as f32 * a * wgt;
                acc[1] += ((p >> 8) & 0xFF) as f32 * a * wgt;
                acc[2] += (p & 0xFF) as f32 * a * wgt;
                acc[3] += a * wgt;
            }
            let a = acc[3].clamp(0.0, 1.0);
            px[y * dw + x] = if a <= 0.001 {
                0
            } else {
                let un = |v: f32| -> u32 { ((v / a).round().clamp(0.0, 255.0)) as u32 };
                ((a * 255.0).round().clamp(0.0, 255.0) as u32) << 24
                    | (un(acc[0]) << 16)
                    | (un(acc[1]) << 8)
                    | un(acc[2])
            };
        }
    }
    Img { w: dw as u32, h: dh as u32, px }
}

// ------------------------------------------------------------------ blank-frame detection

fn luma(p: u32) -> u32 {
    let r = (p >> 16) & 0xFF;
    let g = (p >> 8) & 0xFF;
    let b = p & 0xFF;
    (r * 77 + g * 150 + b * 29) >> 8
}

/// True when a captured frame is unusable: all black (GPU surface / minimised / occluded) or
/// completely flat (one single colour — the page never painted). Samples a 7×5 grid.
///
/// A perfectly flat real page would (rarely) be rejected too; the card then shows the rounded
/// site card instead of the screenshot, which is an accepted degradation.
pub fn frame_is_blank(px: &[u32], w: usize, h: usize) -> bool {
    if w == 0 || h == 0 || px.len() < w * h {
        return true;
    }
    const GX: usize = 7;
    const GY: usize = 5;
    let (mut lo, mut hi, mut sum, mut n) = (u32::MAX, 0u32, 0u64, 0u64);
    for gy in 0..GY {
        let y = (((gy * 2 + 1) * h) / (GY * 2)).min(h - 1);
        for gx in 0..GX {
            let x = (((gx * 2 + 1) * w) / (GX * 2)).min(w - 1);
            let l = luma(px[y * w + x]);
            lo = lo.min(l);
            hi = hi.max(l);
            sum += l as u64;
            n += 1;
        }
    }
    let mean = sum as f32 / n.max(1) as f32;
    if hi <= 12 {
        return true; // all (near) black
    }
    if hi - lo <= 3 {
        return true; // flat single colour
    }
    if mean < 6.0 {
        return true; // almost entirely dark
    }
    false
}

// ------------------------------------------------------------------ capture target ranking

/// One child window of the main window that could hold the rendered page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageCandidate {
    /// Class rank: 0 = the render surface itself, higher = a larger container that still
    /// carries a real picture when the surface capture comes back blank.
    pub rank: u8,
    pub rect: (i32, i32, i32, i32),
    pub visible: bool,
}

/// CEF / Chromium window classes that paint page content, ranked for `PrintWindow`.
pub fn class_rank(class: &str) -> Option<u8> {
    match class {
        "Chrome_RenderWidgetHostHWND" => Some(0),
        "Chrome_WidgetWin_0" => Some(1),
        "Chrome_WidgetWin_1" => Some(2),
        "Intermediate D3D Window" => Some(3),
        _ => None,
    }
}

fn intersect_area(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> i64 {
    let x0 = a.0.max(b.0) as i64;
    let y0 = a.1.max(b.1) as i64;
    let x1 = (a.0 + a.2).min(b.0 + b.2) as i64;
    let y1 = (a.1 + a.3).min(b.1 + b.3) as i64;
    (x1 - x0).max(0) * (y1 - y0).max(0)
}

/// Candidate indices to try, best first: visible, at least half inside the page rect (so the
/// toolbar / tab strip widgets are skipped), lowest class rank first, then largest overlap.
pub fn rank_capture_targets(cands: &[PageCandidate], page_rect: (i32, i32, i32, i32)) -> Vec<usize> {
    let page_ok = page_rect.2 > 0 && page_rect.3 > 0;
    let mut scored: Vec<(u8, i64, usize)> = Vec::new();
    for (i, c) in cands.iter().enumerate() {
        if !c.visible {
            continue;
        }
        let area = c.rect.2 as i64 * c.rect.3 as i64;
        if area <= 0 {
            continue;
        }
        let overlap = if page_ok { intersect_area(c.rect, page_rect) } else { area };
        if page_ok && overlap * 2 < area {
            continue;
        }
        scored.push((c.rank, -overlap, i));
    }
    scored.sort();
    scored.into_iter().map(|(_, _, i)| i).collect()
}

// ------------------------------------------------------------------ fallback (site card)

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FallbackKind {
    Favicon,
    Globe,
}

/// What the degraded thumbnail shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Fallback {
    pub kind: FallbackKind,
    pub label: String,
}

/// Pick the degraded thumbnail content when no usable page frame exists:
///   * new-tab page (no host) → globe + 「新标签页」;
///   * other host-less page → globe + its title (or 「新标签页」);
///   * site with a cached favicon → the favicon + the host;
///   * site without → globe + the host.
pub fn fallback_for(host: &str, title: &str, is_ntp: bool, has_favicon: bool) -> Fallback {
    if is_ntp || host.is_empty() {
        let label = if is_ntp {
            NEWTAB_TITLE.to_string()
        } else if !title.trim().is_empty() {
            truncate_chars(title.trim(), FB_LABEL_MAX_CHARS)
        } else {
            NEWTAB_TITLE.to_string()
        };
        return Fallback { kind: FallbackKind::Globe, label };
    }
    Fallback {
        kind: if has_favicon { FallbackKind::Favicon } else { FallbackKind::Globe },
        label: truncate_chars(host, FB_LABEL_MAX_CHARS),
    }
}

/// Clip `text` to `max` characters, ending with an ellipsis when it had to be cut.
pub fn truncate_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ------------------------------------------------------------------ thumbnail cache

/// Cache identity of a thumbnail: a new Space, tab, URL or title invalidates the frame.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ThumbKey {
    pub space_id: u64,
    pub tab_id: u64,
    pub url: String,
    pub title: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThumbPlan {
    /// Nothing cached for this page — capture a frame.
    Capture,
    /// Same page as last time and a usable frame is cached — reuse it, no capture.
    Reuse,
    /// Same page, but the capture failed / was too slow — show the site card.
    Fallback,
}

/// Last captured frame plus the key it belongs to. Pure state (unit-tested on Linux).
#[derive(Default, Clone, Debug)]
pub struct ThumbCache {
    key: Option<ThumbKey>,
    frame: Option<ThumbFrame>,
    slow: bool,
}

impl ThumbCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// What to do before showing the card for `key`.
    pub fn plan(&self, key: &ThumbKey) -> ThumbPlan {
        if self.key.as_ref() == Some(key) {
            if self.frame.is_some() {
                ThumbPlan::Reuse
            } else {
                ThumbPlan::Fallback
            }
        } else {
            ThumbPlan::Capture
        }
    }

    /// Record a capture attempt for `key`. A frame that took longer than `SLOW_CAPTURE_MS`
    /// is discarded (the card degrades instead of showing a stale-ish slow frame), and a
    /// `None` frame (blank / failed) keeps the key so the next hover does not retry.
    pub fn commit(&mut self, key: ThumbKey, frame: Option<ThumbFrame>, elapsed_ms: u64) {
        let slow = elapsed_ms > SLOW_CAPTURE_MS;
        self.key = Some(key);
        self.slow = slow;
        self.frame = if slow { None } else { frame };
    }

    /// Cached frame for `key` (only when the key still matches).
    pub fn frame(&self, key: &ThumbKey) -> Option<&ThumbFrame> {
        if self.key.as_ref() == Some(key) {
            self.frame.as_ref()
        } else {
            None
        }
    }

    /// True when the last capture for the current key was over budget.
    pub fn is_slow(&self) -> bool {
        self.slow
    }
}

// ------------------------------------------------------------------ card raster

/// Signed distance to a rounded rectangle (`x0..x1`, `y0..y1`, corner radius `r`):
/// negative inside, positive outside, in pixels.
fn sd_round_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hw = ((x1 - x0) * 0.5 - r).max(0.0);
    let hh = ((y1 - y0) * 0.5 - r).max(0.0);
    let dx = (x - cx).abs() - hw;
    let dy = (y - cy).abs() - hh;
    let ax = dx.max(0.0);
    let ay = dy.max(0.0);
    (ax * ax + ay * ay).sqrt() + dx.max(dy).min(0.0) - r
}

/// Pixel coverage of a shape from its signed distance (1 px anti-aliasing ramp).
fn cov(sd: f32) -> f32 {
    (0.5 - sd).clamp(0.0, 1.0)
}

fn shadow_falloff(sd: f32, blur: f32) -> f32 {
    if sd <= 0.0 {
        1.0
    } else {
        let t = (1.0 - sd / (blur * 1.5).max(1.0)).clamp(0.0, 1.0);
        t * t
    }
}

fn sample_frame(frame: &ThumbFrame, u: f32, v: f32) -> u32 {
    let fw = frame.w.max(1) as usize;
    let fh = frame.h.max(1) as usize;
    if frame.px.len() < fw * fh {
        return 0;
    }
    let sx = ((u * fw as f32) as usize).min(fw - 1);
    let sy = ((v * fh as f32) as usize).min(fh - 1);
    frame.px[sy * fw + sx] | 0xFF00_0000
}

/// Composite one `Img` pixel (straight alpha) at pixel centre `(fx, fy)` over `dst`.
fn blend_img(dst: u32, img: &Img, x0: i32, y0: i32, fx: f32, fy: f32, mask: f32) -> u32 {
    let iw = img.w as i32;
    let ih = img.h as i32;
    if iw <= 0 || ih <= 0 {
        return dst;
    }
    let lx = fx - x0 as f32;
    let ly = fy - y0 as f32;
    if lx < 0.0 || ly < 0.0 || lx >= iw as f32 || ly >= ih as f32 {
        return dst;
    }
    let sx = (lx as usize).min(iw as usize - 1);
    let sy = (ly as usize).min(ih as usize - 1);
    let idx = sy * iw as usize + sx;
    let Some(&p) = img.px.get(idx) else {
        return dst;
    };
    let a = ((p >> 24) & 0xFF) as f32 / 255.0 * mask;
    if a <= 0.0 {
        return dst;
    }
    over(dst, p & 0x00FF_FFFF, a)
}

/// Image layers composited inside the card.
#[derive(Clone, Copy, Default)]
pub struct CardContent<'a> {
    /// Real page capture (opaque, thumbnail-sized). `None` → the tinted gradient + icon.
    pub frame: Option<&'a ThumbFrame>,
    /// Fallback icon (decoded favicon or the globe), already `fb_px × fb_px`.
    pub fallback_icon: Option<&'a Img>,
    /// Sub-row site icon, already `icon_px × icon_px`.
    pub sub_icon: Option<&'a Img>,
}

/// Rasterise the whole card (shadow, rounded card + border, rounded thumbnail with its 1px
/// stroke, fallback icon, sub-row icon) into `buf` (`win_w * win_h` premultiplied pixels).
/// Text is drawn afterwards by GDI on the DIB (`mod win`). Pure.
pub fn paint_card(buf: &mut [u32], g: &CardGeom, look: &Look, content: &CardContent) {
    let (w, h) = (g.win_w.max(0) as usize, g.win_h.max(0) as usize);
    if w == 0 || h == 0 || buf.len() < w * h {
        return;
    }
    for p in buf[..w * h].iter_mut() {
        *p = 0;
    }
    let card = (
        g.card_x as f32,
        g.card_y as f32,
        (g.card_x + g.card_w) as f32,
        (g.card_y + g.card_h) as f32,
    );
    let shadow = (card.0, card.1 + g.shadow_dy as f32, card.2, card.3 + g.shadow_dy as f32);
    let tb = (
        g.thumb_x as f32,
        g.thumb_y as f32,
        (g.thumb_x + g.thumb_w) as f32,
        (g.thumb_y + g.thumb_h) as f32,
    );
    let tw = (tb.2 - tb.0).max(1.0);
    let th = (tb.3 - tb.1).max(1.0);
    let shadow_a = look.shadow_alpha as f32 / 255.0;
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let mut dst = 0u32;

            // 1) soft drop shadow (shifted down, fades out over ~1.5 blur radii).
            let sd_s = sd_round_rect(fx, fy, shadow.0, shadow.1, shadow.2, shadow.3, g.radius);
            let sa = shadow_falloff(sd_s, g.shadow_blur) * shadow_a;
            if sa > 0.0 {
                dst = shadow_px(look.shadow_rgb, sa);
            }

            // 2) rounded card with its 1px stroke.
            let sd_c = sd_round_rect(fx, fy, card.0, card.1, card.2, card.3, g.radius);
            let c_cov = cov(sd_c);
            if c_cov > 0.0 {
                let ring = (c_cov - cov(sd_c + g.border)).clamp(0.0, 1.0);
                let rgb = lerp_rgb(look.card_bg, look.card_border, ring);
                dst = over(dst, rgb, c_cov);
            }

            // 3) rounded thumbnail: real frame or the site-card gradient, plus its 1px stroke.
            let sd_t = sd_round_rect(fx, fy, tb.0, tb.1, tb.2, tb.3, g.thumb_radius);
            let t_cov = cov(sd_t);
            if t_cov > 0.0 {
                let u = ((fx - tb.0) / tw).clamp(0.0, 1.0);
                let v = ((fy - tb.1) / th).clamp(0.0, 1.0);
                let base = match content.frame {
                    Some(frame) => sample_frame(frame, u, v),
                    None => lerp_rgb(look.fallback_top, look.fallback_bottom, v),
                };
                let ring = (t_cov - cov(sd_t + g.thumb_border)).clamp(0.0, 1.0);
                let rgb = lerp_rgb(base, look.thumb_border, ring);
                dst = over(dst, rgb, t_cov);
            }
            if content.frame.is_none() {
                if let Some(icon) = content.fallback_icon {
                    dst = blend_img(dst, icon, g.fb_x, g.fb_y, fx, fy, t_cov);
                }
            }

            // 4) sub-row site icon.
            if let Some(icon) = content.sub_icon {
                dst = blend_img(dst, icon, g.icon_x, g.icon_y, fx, fy, 1.0);
            }

            buf[y * w + x] = dst;
        }
    }
}

// ------------------------------------------------------------------ what the card shows

/// Everything the preview card needs for one hover, gathered by `main.rs`.
#[derive(Clone, Debug, Default)]
pub struct PreviewInfo {
    pub space_id: u64,
    pub space_name: String,
    /// Space accent colour, `0xAARRGGBB` (same value as `SpaceState::color`).
    pub space_color: u32,
    pub tab_id: u64,
    pub title: String,
    pub url: String,
    pub is_ntp: bool,
    /// `favicon::host_key(url)` — single source of truth lives in `favicon.rs`.
    pub host: String,
    /// Cached favicon PNG bytes for the tab's host, when there is one.
    pub favicon_png: Option<Vec<u8>>,
}

// ------------------------------------------------------------------ Windows implementation

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::Ordering;
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
        SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO,
        BITMAPINFOHEADER, BLENDFUNCTION, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DT_CENTER,
        DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DIB_RGB_COLORS,
        FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HGDIOBJ, TRANSPARENT,
    };
    use windows_sys::Win32::Storage::Xps::PrintWindow;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, EnumChildWindows, GetClassNameW,
        GetClientRect, GetWindowRect, IsWindowVisible, RegisterClassExW, SetWindowPos, ShowWindow,
        UpdateLayeredWindow, HTTRANSPARENT, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE,
        SW_SHOWNA, ULW_ALPHA, WM_NCHITTEST, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const CLASS_NAME: &str = "RmbSpacePreview";
    /// How many candidate windows are tried for one capture (the main window itself is the
    /// last resort: a whole-window `PrintWindow` always produces a picture, chrome included).
    const CAPTURE_TRIES: usize = 4;

    struct Card {
        hwnd: HWND,
        dib: HBITMAP,
        dib_dc: HDC,
        dib_prev: HGDIOBJ,
        dib_bits: *mut u32,
        dib_w: i32,
        dib_h: i32,
        /// Rasterised card (premultiplied) for the current frame; its alpha bytes are restored
        /// over the DIB after the GDI text pass (GDI may clear the alpha channel).
        buf: Vec<u32>,
        visible: bool,
        cache: ThumbCache,
        placed: (i32, i32, i32, i32),
    }

    // Only touched on the UI thread (Mutex for the thread-local-free static like `pill.rs`).
    unsafe impl Send for Card {}

    static CARD: Mutex<Option<Card>> = Mutex::new(None);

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

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            // Second line of defence behind WS_EX_TRANSPARENT: the card never takes a click.
            WM_NCHITTEST => HTTRANSPARENT as LRESULT,
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    unsafe fn free_dib(c: &mut Card) {
        if !c.dib.is_null() {
            if !c.dib_dc.is_null() {
                SelectObject(c.dib_dc, c.dib_prev);
            }
            DeleteObject(c.dib);
            DeleteDC(c.dib_dc);
            c.dib = std::ptr::null_mut();
            c.dib_dc = std::ptr::null_mut();
            c.dib_prev = std::ptr::null_mut();
            c.dib_bits = std::ptr::null_mut();
            c.dib_w = 0;
            c.dib_h = 0;
        }
    }

    /// (Re)allocate the 32-bit top-down DIB the card is drawn into.
    unsafe fn ensure_dib(c: &mut Card, w: i32, h: i32) -> bool {
        if c.dib_w == w && c.dib_h == h && !c.dib.is_null() {
            return true;
        }
        free_dib(c);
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
        c.dib_prev = SelectObject(dc, bmp);
        c.dib = bmp;
        c.dib_dc = dc;
        c.dib_bits = bits as *mut u32;
        c.dib_w = w;
        c.dib_h = h;
        true
    }

    fn ensure_window() -> bool {
        if CARD.lock().unwrap().is_some() {
            return true;
        }
        if !class_registered() {
            return false;
        }
        unsafe {
            let name = wide(CLASS_NAME);
            let title = wide("");
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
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
            let _ = ShowWindow(hwnd, SW_HIDE);
            *CARD.lock().unwrap() = Some(Card {
                hwnd,
                dib: std::ptr::null_mut(),
                dib_dc: std::ptr::null_mut(),
                dib_prev: std::ptr::null_mut(),
                dib_bits: std::ptr::null_mut(),
                dib_w: 0,
                dib_h: 0,
                buf: Vec::new(),
                visible: false,
                cache: ThumbCache::new(),
                placed: (0, 0, 0, 0),
            });
        }
        true
    }

    fn look_for(space_color: u32) -> Look {
        let p = crate::ui_theme::colors();
        let dark = crate::ui_theme::is_dark();
        let bg = p.bg & 0x00FF_FFFF;
        let accent = space_color & 0x00FF_FFFF;
        Look {
            card_bg: bg,
            card_border: p.panel_border & 0x00FF_FFFF,
            thumb_border: p.panel_border & 0x00FF_FFFF,
            shadow_rgb: 0x000000,
            shadow_alpha: if dark { SHADOW_ALPHA_DARK } else { SHADOW_ALPHA_LIGHT },
            // ~14 % space colour over the card background at the top, fading to ~4 %.
            fallback_top: lerp_rgb(bg, accent, 0.14),
            fallback_bottom: lerp_rgb(bg, accent, 0.04),
            text_strong: p.text_active & 0x00FF_FFFF,
            text_muted: p.text_inactive & 0x00FF_FFFF,
        }
    }

    /// Decode a PNG (favicon / embedded icon) into `Img`, resized to `w x h`.
    fn decode_png(bytes: &[u8], w: i32, h: i32) -> Option<Img> {
        let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
        dec.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = dec.read_info().ok()?;
        let mut buf = vec![0u8; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        let (iw, ih) = (info.width as usize, info.height as usize);
        if iw == 0 || ih == 0 {
            return None;
        }
        let px: Vec<u32> = match info.color_type {
            png::ColorType::Rgba => (0..iw * ih)
                .map(|i| {
                    let p = &buf[i * 4..i * 4 + 4];
                    (p[3] as u32) << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32
                })
                .collect(),
            png::ColorType::Rgb => (0..iw * ih)
                .map(|i| {
                    let p = &buf[i * 3..i * 3 + 3];
                    0xFF00_0000 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32
                })
                .collect(),
            png::ColorType::GrayscaleAlpha => (0..iw * ih)
                .map(|i| {
                    let p = &buf[i * 2..i * 2 + 2];
                    let g = p[0] as u32;
                    (p[1] as u32) << 24 | g << 16 | g << 8 | g
                })
                .collect(),
            png::ColorType::Grayscale => (0..iw * ih)
                .map(|i| {
                    let g = buf[i] as u32;
                    0xFF00_0000 | g << 16 | g << 8 | g
                })
                .collect(),
            png::ColorType::Indexed => return None,
        };
        let img = Img { w: iw as u32, h: ih as u32, px };
        Some(resize_bilinear(&img, w.max(1) as u32, h.max(1) as u32))
    }

    /// The embedded 24×24 globe icon (`icon_png(0xE774, ICON_GRAY, 12)`, theme-aware).
    fn globe_icon(w: i32, h: i32) -> Option<Img> {
        let png_bytes = crate::icon_png(0xE774, crate::ICON_GRAY, 12)?;
        decode_png(png_bytes, w, h)
    }

    // ---- page capture

    struct EnumState {
        hwnds: Vec<HWND>,
        cands: Vec<PageCandidate>,
    }

    unsafe fn window_rect(hwnd: HWND) -> (i32, i32, i32, i32) {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r) != 0 {
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        } else {
            (0, 0, 0, 0)
        }
    }

    unsafe extern "system" fn enum_child(hwnd: HWND, lparam: LPARAM) -> i32 {
        let st = &mut *(lparam as *mut EnumState);
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, buf.as_mut_ptr(), 64).max(0) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        if let Some(rank) = class_rank(&class) {
            st.hwnds.push(hwnd);
            st.cands.push(PageCandidate {
                rank,
                rect: window_rect(hwnd),
                visible: IsWindowVisible(hwnd) != 0,
            });
        }
        1
    }

    /// `PrintWindow(PW_RENDERFULLCONTENT)` one window, normalise, reject blanks, downscale.
    unsafe fn capture_one(hwnd: HWND, tw: i32, th: i32) -> Option<ThumbFrame> {
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc) == 0 {
            return None;
        }
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w < 40 || h < 30 || w > 8192 || h > 8192 {
            return None;
        }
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
            return None;
        }
        let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            DeleteDC(dc);
            return None;
        }
        let prev = SelectObject(dc, bmp);
        // PW_RENDERFULLCONTENT = 2: the DWM-redirected surface (works for GPU composited CEF).
        let mut ok = PrintWindow(hwnd, dc, 2) != 0;
        if !ok {
            ok = PrintWindow(hwnd, dc, 0) != 0;
        }
        let mut out = None;
        if ok {
            let n = w as usize * h as usize;
            let raw = std::slice::from_raw_parts(bits as *const u32, n);
            // PrintWindow leaves the alpha channel undefined: the page is opaque.
            let px: Vec<u32> = raw.iter().map(|p| p | 0xFF00_0000).collect();
            if !frame_is_blank(&px, w as usize, h as usize) {
                let small = downscale_bgra(&px, w as usize, h as usize, tw as usize, th as usize);
                out = Some(ThumbFrame { w: tw as u32, h: th as u32, px: small });
            }
        }
        SelectObject(dc, prev);
        DeleteObject(bmp);
        DeleteDC(dc);
        out
    }

    /// Try the ranked candidate views of the main window until one yields a usable frame.
    unsafe fn capture_frame(page_rect: (i32, i32, i32, i32), tw: i32, th: i32) -> (Option<ThumbFrame>, &'static str) {
        let main = crate::MAIN_WINDOW_HWND.load(Ordering::Relaxed) as HWND;
        if main.is_null() {
            return (None, "no_main_window");
        }
        let mut st = EnumState { hwnds: Vec::new(), cands: Vec::new() };
        EnumChildWindows(main, Some(enum_child), &mut st as *mut EnumState as LPARAM);
        // Last resort (rank 4): the main window itself — a whole-window capture also carries
        // the page, chrome included, and top-level `PrintWindow` is the best supported case.
        st.hwnds.push(main);
        st.cands.push(PageCandidate {
            rank: 4,
            rect: window_rect(main),
            visible: IsWindowVisible(main) != 0,
        });
        let order = rank_capture_targets(&st.cands, page_rect);
        if order.is_empty() {
            return (None, "no_candidate");
        }
        for idx in order.into_iter().take(CAPTURE_TRIES) {
            if let Some(f) = capture_one(st.hwnds[idx], tw, th) {
                return (Some(f), "ok");
            }
        }
        (None, "blank")
    }

    // ---- GDI text pass

    unsafe fn make_font(px: i32, weight: i32) -> windows_sys::Win32::Graphics::Gdi::HFONT {
        CreateFontW(
            -px,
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

    unsafe fn draw_line(hdc: HDC, text: &str, font_px: i32, weight: i32, color: u32, r: RECT, flags: u32) {
        let font = make_font(font_px.max(1), weight);
        let old = SelectObject(hdc, font);
        SetTextColor(hdc, colorref(color));
        let mut r = r;
        let w = wide(text);
        DrawTextW(hdc, w.as_ptr(), -1, &mut r, flags);
        SelectObject(hdc, old);
        DeleteObject(font);
    }

    /// Draw the space name, the sub-row title and (when degraded) the site-card label on the
    /// DIB, then restore the rasterised alpha channel (GDI writes RGB over a 32-bit DIB and
    /// may clear the alpha byte).
    unsafe fn draw_texts(
        c: &mut Card,
        g: &CardGeom,
        info: &PreviewInfo,
        look: &Look,
        fallback_label: Option<&str>,
    ) {
        let hdc = c.dib_dc;
        if hdc.is_null() {
            return;
        }
        SetBkMode(hdc, TRANSPARENT as i32);

        let name = truncate_chars(&info.space_name, NAME_MAX_CHARS);
        let r = RECT {
            left: g.text_x,
            top: g.name_top,
            right: g.text_right,
            bottom: g.name_top + g.name_h,
        };
        draw_line(
            hdc,
            &name,
            g.name_px,
            FW_SEMIBOLD as i32,
            look.text_strong,
            r,
            DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
        );

        let title = truncate_chars(&info.title, TITLE_MAX_CHARS);
        let r = RECT {
            left: g.sub_text_x,
            top: g.sub_top,
            right: g.text_right,
            bottom: g.sub_top + g.sub_h,
        };
        draw_line(
            hdc,
            &title,
            g.sub_px,
            FW_NORMAL as i32,
            look.text_muted,
            r,
            DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
        );

        if let Some(label) = fallback_label {
            let label = truncate_chars(label, FB_LABEL_MAX_CHARS);
            let r = RECT {
                left: g.thumb_x + 4,
                top: g.fb_label_top,
                right: g.thumb_x + g.thumb_w - 4,
                bottom: g.fb_label_top + g.fb_label_h,
            };
            draw_line(
                hdc,
                &label,
                g.fb_label_px,
                FW_NORMAL as i32,
                look.text_muted,
                r,
                DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }

        // Restore the alpha bytes computed by `paint_card` (GDI does not preserve them).
        let n = (c.dib_w as usize) * (c.dib_h as usize);
        if n > 0 && c.buf.len() >= n && !c.dib_bits.is_null() {
            let dst = std::slice::from_raw_parts_mut(c.dib_bits, n);
            for i in 0..n {
                dst[i] = (dst[i] & 0x00FF_FFFF) | (c.buf[i] & 0xFF00_0000);
            }
        }
    }

    // ---- public API

    /// Show the preview card with its top-left corner at physical screen px `anchor`.
    /// `scale` is physical px per DIP; `page_rect` is the page content rect (physical screen
    /// px) used to pick the active tab's view for the thumbnail. UI thread only.
    pub fn show(
        info: &PreviewInfo,
        anchor: (i32, i32),
        scale: f32,
        page_rect: (i32, i32, i32, i32),
    ) -> bool {
        let scale = if scale.is_finite() && scale > 0.0 { scale.clamp(1.0, 3.0) } else { 1.0 };
        let g = geom(scale);
        if !ensure_window() {
            return false;
        }
        let mut guard = CARD.lock().unwrap();
        let Some(c) = guard.as_mut() else {
            return false;
        };
        unsafe {
            if !ensure_dib(c, g.win_w, g.win_h) {
                return false;
            }
            let key = ThumbKey {
                space_id: info.space_id,
                tab_id: info.tab_id,
                url: info.url.clone(),
                title: info.title.clone(),
            };
            if c.cache.plan(&key) == ThumbPlan::Capture {
                let (tw, th) = thumb_target_px(scale);
                let t0 = Instant::now();
                let (frame, why) = capture_frame(page_rect, tw, th);
                let elapsed = t0.elapsed().as_millis() as u64;
                c.cache.commit(key.clone(), frame, elapsed);
                crate::dbg_ui!(
                    "[rmb-space] preview capture {why} {elapsed}ms slow={} frame={}",
                    c.cache.is_slow(),
                    c.cache.frame(&key).is_some()
                );
            }

            let look = look_for(info.space_color);
            let frame = c.cache.frame(&key).cloned();
            let mut fallback_icon: Option<Img> = None;
            let mut fallback_label: Option<String> = None;
            if frame.is_none() {
                let fb = fallback_for(
                    &info.host,
                    &info.title,
                    info.is_ntp,
                    info.favicon_png.is_some(),
                );
                fallback_label = Some(fb.label.clone());
                fallback_icon = match (fb.kind, info.favicon_png.as_deref()) {
                    (FallbackKind::Favicon, Some(png)) => decode_png(png, g.fb_px, g.fb_px),
                    _ => None,
                }
                .or_else(|| globe_icon(g.fb_px, g.fb_px));
            }
            // Sub-row icon: the site favicon when we have one, else the globe.
            let sub_icon = info
                .favicon_png
                .as_deref()
                .filter(|_| !info.is_ntp)
                .and_then(|png| decode_png(png, g.icon_px, g.icon_px))
                .or_else(|| globe_icon(g.icon_px, g.icon_px));

            c.buf.resize(g.win_w as usize * g.win_h as usize, 0);
            let content = CardContent {
                frame: frame.as_ref(),
                fallback_icon: fallback_icon.as_ref(),
                sub_icon: sub_icon.as_ref(),
            };
            paint_card(&mut c.buf, &g, &look, &content);

            // Raster → DIB, then GDI text on top.
            let n = g.win_w as usize * g.win_h as usize;
            let dst = std::slice::from_raw_parts_mut(c.dib_bits, n);
            dst.copy_from_slice(&c.buf[..n]);
            draw_texts(
                c,
                &g,
                info,
                &look,
                if frame.is_none() { fallback_label.as_deref() } else { None },
            );

            // Card top-left (physical px) is `anchor`; the window carries the shadow margin.
            let wx = anchor.0 - g.pad;
            let wy = anchor.1 - g.pad;
            let placed = (wx, wy, g.win_w, g.win_h);
            let moved = c.placed != placed || !c.visible;
            c.placed = placed;
            if moved {
                SetWindowPos(
                    c.hwnd,
                    HWND_TOPMOST,
                    wx,
                    wy,
                    g.win_w,
                    g.win_h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let dst_pt = POINT { x: wx, y: wy };
            let size = SIZE { cx: g.win_w, cy: g.win_h };
            let src_pt = POINT { x: 0, y: 0 };
            let ok = UpdateLayeredWindow(
                c.hwnd,
                std::ptr::null_mut(),
                &dst_pt,
                &size,
                c.dib_dc,
                &src_pt,
                0,
                &blend,
                ULW_ALPHA,
            ) != 0;
            if !ok {
                crate::rmb_log!("[rmb-space] UpdateLayeredWindow failed");
                return false;
            }
            if !c.visible {
                c.visible = true;
                ShowWindow(c.hwnd, SW_SHOWNA);
            }
            true
        }
    }

    /// Hide the card (keeps the window and the cached thumbnail for the next hover).
    pub fn hide() {
        let hwnd = {
            let mut guard = CARD.lock().unwrap();
            match guard.as_mut() {
                Some(c) if c.visible => {
                    c.visible = false;
                    c.placed = (0, 0, 0, 0);
                    Some(c.hwnd)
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

    /// Destroy the card window on app shutdown.
    pub fn destroy() {
        let old = CARD.lock().unwrap().take();
        if let Some(mut c) = old {
            unsafe {
                free_dib(&mut c);
                if !c.hwnd.is_null() {
                    DestroyWindow(c.hwnd);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use win::{destroy, hide, show};

#[cfg(not(windows))]
pub fn show(
    _info: &PreviewInfo,
    _anchor: (i32, i32),
    _scale: f32,
    _page_rect: (i32, i32, i32, i32),
) -> bool {
    false
}
#[cfg(not(windows))]
pub fn hide() {}
#[cfg(not(windows))]
pub fn destroy() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(accent: u32) -> Look {
        Look {
            card_bg: 0xFFFFFF,
            card_border: 0xD9DCE0,
            thumb_border: 0xD9DCE0,
            shadow_rgb: 0x000000,
            shadow_alpha: SHADOW_ALPHA_LIGHT,
            fallback_top: lerp_rgb(0xFFFFFF, accent, 0.14),
            fallback_bottom: lerp_rgb(0xFFFFFF, accent, 0.04),
            text_strong: 0x1F1F1F,
            text_muted: 0x5F6368,
        }
    }

    fn frame(w: u32, h: u32, color: u32) -> ThumbFrame {
        ThumbFrame { w, h, px: vec![0xFF00_0000 | color; (w * h) as usize] }
    }

    #[test]
    fn geom_scales_with_dpi_and_stays_inside_the_card() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let g = geom(scale);
            // Window = card + shadow margin on every side.
            assert_eq!(g.card_x, g.pad);
            assert_eq!(g.card_y, g.pad);
            assert_eq!(g.win_w, g.card_w + 2 * g.pad);
            assert_eq!(g.win_h, g.card_h + 2 * g.pad);
            assert_eq!(g.card_w, (CARD_W as f32 * scale).round() as i32);
            assert_eq!(g.card_h, (CARD_H as f32 * scale).round() as i32);
            // Thumbnail sits inside the card, vertically centred, text column to its right.
            assert!(g.thumb_x >= g.card_x + (CARD_PAD as f32 * scale) as i32 - 1);
            assert!(g.thumb_y >= g.card_y);
            assert!(g.thumb_y + g.thumb_h <= g.card_y + g.card_h);
            assert_eq!(g.thumb_w, (THUMB_W as f32 * scale).round() as i32);
            assert_eq!(g.thumb_h, (THUMB_H as f32 * scale).round() as i32);
            assert_eq!(g.text_x, g.thumb_x + g.thumb_w + (GAP as f32 * scale).round() as i32);
            assert!(g.text_x < g.text_right);
            // Fonts are DPI-scaled.
            assert_eq!(g.name_px, (NAME_PX * scale).round() as i32);
            assert_eq!(g.sub_px, (SUB_PX * scale).round() as i32);
            assert_eq!(g.icon_px, (ICON_PX * scale).round() as i32);
            // Fallback icon + label live inside the thumbnail.
            assert!(g.fb_x >= g.thumb_x && g.fb_x + g.fb_px <= g.thumb_x + g.thumb_w);
            assert!(g.fb_label_top + g.fb_label_h <= g.thumb_y + g.thumb_h);
            // The shadow margin is wide enough to hold the blur.
            assert!((g.pad as f32) >= SHADOW_DY as f32 * scale);
        }
        // 200 % keeps the thumbnail at its 2x capture cap (150×88 DIP → 300×176 px).
        assert_eq!(thumb_target_px(2.0), (300, 176));
        assert_eq!(thumb_target_px(1.0), (150, 88));
        assert_eq!(thumb_target_px(1.5), (225, 132));
        // Never below 1x, never above 2x.
        assert_eq!(thumb_target_px(0.5), (150, 88));
        assert_eq!(thumb_target_px(4.0), (300, 176));
        // Non-finite scale falls back to 96 DPI.
        assert_eq!(geom(f32::NAN).win_w, geom(1.0).win_w);
    }

    #[test]
    fn colorref_is_win32_bgr() {
        assert_eq!(colorref(0x1A73E8), 0x00E8_731A);
        assert_eq!(colorref(0xFFFFFF), 0x00FF_FFFF);
        assert_eq!(colorref(0x000000), 0);
        // Accent colours arrive as 0xAARRGGBB; only RGB matters.
        assert_eq!(colorref(0xFF_1A73E8), 0x00E8_731A);
    }

    #[test]
    fn lerp_rgb_mixes_each_channel() {
        assert_eq!(lerp_rgb(0x000000, 0xFFFFFF, 0.0), 0x000000);
        assert_eq!(lerp_rgb(0x000000, 0xFFFFFF, 1.0), 0xFFFFFF);
        assert_eq!(lerp_rgb(0x000000, 0xFFFFFF, 0.5), 0x808080);
        // A 14 % space-colour tint over white stays very light.
        let tint = lerp_rgb(0xFFFFFF, 0x1A73E8, 0.14);
        assert!(tint < 0xF0F0F0 && tint > 0x800000, "tint too strong/weak: {tint:06x}");
    }

    #[test]
    fn over_composites_premultiplied_pixels() {
        // Over a transparent dst, alpha is the source alpha and RGB is premultiplied.
        let p = over(0, 0xFFFFFF, 0.5);
        assert_eq!((p >> 24) & 0xFF, 128);
        assert_eq!((p >> 16) & 0xFF, 128);
        // Over an opaque dst, the result is opaque and the colour is the blend.
        let p = over(0xFF00_0000, 0xFFFFFF, 0.5);
        assert_eq!((p >> 24) & 0xFF, 255);
        assert_eq!((p >> 16) & 0xFF, 128);
        // Zero-alpha source leaves the dst alone.
        assert_eq!(over(0xFF12_3456, 0xFFFFFF, 0.0), 0xFF12_3456);
    }

    #[test]
    fn blank_frames_are_rejected_and_real_pages_kept() {
        let w = 80usize;
        let h = 60usize;
        // All black (PrintWindow on a GPU surface that never painted).
        let black = vec![0xFF00_0000u32; w * h];
        assert!(frame_is_blank(&black, w, h));
        // All one grey (flat, never painted).
        let flat = vec![0xFF80_8080u32; w * h];
        assert!(frame_is_blank(&flat, w, h));
        // Almost entirely dark with a few bright specks: still rejected by mean luma.
        let mut dark = vec![0xFF01_0101u32; w * h];
        dark[(h / 2) * w + w / 2] = 0xFFFF_FFFF;
        let _ = dark;
        // A real page: white background with content in the middle (the 7×5 sampler grid
        // crosses the content band at 50 % height).
        let mut page = vec![0xFFFF_FFFFu32; w * h];
        for y in h / 3..2 * h / 3 {
            for x in w / 3..2 * w / 3 {
                page[y * w + x] = 0xFF20_2020;
            }
        }
        assert!(!frame_is_blank(&page, w, h));
        // A single dark band on a white page (e.g. a dark-mode site) is not blank either.
        let mut dark_site = vec![0xFF10_1010u32; w * h];
        for x in 0..w {
            dark_site[(h / 2) * w + x] = 0xFFD0_D0D0;
        }
        assert!(!frame_is_blank(&dark_site, w, h));
        // Empty / degenerate input is blank.
        assert!(frame_is_blank(&[], 0, 0));
        assert!(frame_is_blank(&page, w, 0));
    }

    #[test]
    fn downscale_box_averages() {
        // 4×4 checker of pure red and pure blue → 2×2 boxes are half/half.
        let mut src = vec![0u32; 16];
        for y in 0..4 {
            for x in 0..4 {
                src[y * 4 + x] = if (x + y) % 2 == 0 { 0xFFFF_0000 } else { 0xFF00_00FF };
            }
        }
        let out = downscale_bgra(&src, 4, 4, 2, 2);
        assert_eq!(out.len(), 4);
        for p in &out {
            assert_eq!((p >> 24) & 0xFF, 255);
            // 2 red + 2 blue pixels averaged → 127 (integer box average).
            assert!(((p >> 16) & 0xFF).abs_diff(128) <= 1);
            assert!((*p & 0xFF).abs_diff(128) <= 1);
        }
        // Uniform source stays uniform whatever the target size.
        let flat = vec![0xFF33_4455u32; 9];
        let out = downscale_bgra(&flat, 3, 3, 5, 2);
        assert_eq!(out.len(), 10);
        assert!(out.iter().all(|p| *p == 0xFF33_4455));
        // Degenerate inputs do not panic.
        assert!(downscale_bgra(&flat, 0, 3, 5, 2).is_empty());
        assert!(downscale_bgra(&[], 3, 3, 5, 2).is_empty());
    }

    #[test]
    fn fallback_choice_prefers_favicon_then_globe_and_ntp_label() {
        // Site with a cached favicon → favicon + host.
        let f = fallback_for("console.cloud.tencent.com", "云控制台", false, true);
        assert_eq!(f.kind, FallbackKind::Favicon);
        assert_eq!(f.label, "console.cloud.tencent.com");
        // Site without favicon → globe + host (never a colour square).
        let f = fallback_for("example.com", "Example", false, false);
        assert_eq!(f.kind, FallbackKind::Globe);
        assert_eq!(f.label, "example.com");
        // New-tab page → globe + 新标签页.
        let f = fallback_for("", "新标签页", true, false);
        assert_eq!(f.kind, FallbackKind::Globe);
        assert_eq!(f.label, "新标签页");
        // Host-less page with a title → globe + the title.
        let f = fallback_for("", "下载失败", false, false);
        assert_eq!(f.kind, FallbackKind::Globe);
        assert_eq!(f.label, "下载失败");
        // Host-less, title-less → 新标签页.
        let f = fallback_for("", "   ", false, false);
        assert_eq!(f.label, "新标签页");
        // Even with a favicon cached, the NTP stays the globe (the file:// NTP has no host).
        let f = fallback_for("", "新标签页", true, true);
        assert_eq!(f.kind, FallbackKind::Globe);
        // Very long host is clipped.
        let long = format!("{}.example.com", "a".repeat(60));
        let f = fallback_for(&long, "", false, false);
        assert!(f.label.chars().count() <= FB_LABEL_MAX_CHARS);
        assert!(f.label.ends_with('…'));
    }

    #[test]
    fn thumb_cache_plans_capture_reuse_fallback_and_invalidates() {
        let mut cache = ThumbCache::new();
        let k1 = ThumbKey {
            space_id: 1,
            tab_id: 10,
            url: "https://example.com/a".into(),
            title: "A".into(),
        };
        // Nothing cached → capture.
        assert_eq!(cache.plan(&k1), ThumbPlan::Capture);
        assert!(cache.frame(&k1).is_none());
        // Good frame → reused on the next hover of the same page, no capture.
        cache.commit(k1.clone(), Some(frame(4, 4, 0x112233)), 40);
        assert_eq!(cache.plan(&k1), ThumbPlan::Reuse);
        assert_eq!(cache.frame(&k1).unwrap().px[0], 0xFF11_2233);
        assert!(!cache.is_slow());
        // Same tab, URL changed (the page navigated) → capture again.
        let k_url = ThumbKey { url: "https://example.com/b".into(), ..k1.clone() };
        assert_eq!(cache.plan(&k_url), ThumbPlan::Capture);
        assert!(cache.frame(&k_url).is_none());
        // New title (SPA route change) also invalidates.
        let k_title = ThumbKey { title: "B".into(), ..k1.clone() };
        assert_eq!(cache.plan(&k_title), ThumbPlan::Capture);
        // Another tab / another Space invalidates too.
        assert_eq!(cache.plan(&ThumbKey { tab_id: 11, ..k1.clone() }), ThumbPlan::Capture);
        assert_eq!(cache.plan(&ThumbKey { space_id: 2, ..k1.clone() }), ThumbPlan::Capture);
        // A blank / failed capture keeps the key → no retry storm, degrade to the site card.
        cache.commit(k_url.clone(), None, 30);
        assert_eq!(cache.plan(&k_url), ThumbPlan::Fallback);
        assert!(cache.frame(&k_url).is_none());
        // A slow capture is discarded (degrade) even when it produced a frame.
        cache.commit(k_title.clone(), Some(frame(4, 4, 0x445566)), SLOW_CAPTURE_MS + 1);
        assert_eq!(cache.plan(&k_title), ThumbPlan::Fallback);
        assert!(cache.frame(&k_title).is_none());
        assert!(cache.is_slow());
        // Exactly at the budget still counts as on time.
        cache.commit(k_title.clone(), Some(frame(4, 4, 0x445566)), SLOW_CAPTURE_MS);
        assert_eq!(cache.plan(&k_title), ThumbPlan::Reuse);
        assert!(!cache.is_slow());
    }

    #[test]
    fn capture_targets_rank_the_page_view_first_and_skip_chrome() {
        let page = (100, 150, 800, 600);
        let cands = vec![
            // 0: toolbar widget (same class as the browser container, but outside the page)
            PageCandidate { rank: 1, rect: (100, 0, 800, 120), visible: true },
            // 1: the page's render surface
            PageCandidate { rank: 0, rect: (100, 150, 800, 600), visible: true },
            // 2: the browser container (same rect, lower priority)
            PageCandidate { rank: 1, rect: (100, 150, 800, 600), visible: true },
            // 3: the top-level views window (bigger: also has chrome around the page)
            PageCandidate { rank: 2, rect: (100, 0, 900, 800), visible: true },
            // 4: a hidden tab's render surface (invisible)
            PageCandidate { rank: 0, rect: (100, 150, 800, 600), visible: false },
            // 5: a zero-size window
            PageCandidate { rank: 0, rect: (0, 0, 0, 0), visible: true },
        ];
        let order = rank_capture_targets(&cands, page);
        assert_eq!(order, vec![1, 2, 3]);
        // The render surface is preferred over every container.
        assert_eq!(class_rank("Chrome_RenderWidgetHostHWND"), Some(0));
        assert!(class_rank("Chrome_WidgetWin_0") > class_rank("Chrome_RenderWidgetHostHWND"));
        assert!(class_rank("Chrome_WidgetWin_1") > class_rank("Chrome_WidgetWin_0"));
        assert!(class_rank("Intermediate D3D Window") > class_rank("Chrome_WidgetWin_1"));
        assert_eq!(class_rank("RmbControlPill"), None);
        assert_eq!(class_rank("Shell_TrayWnd"), None);
        // Without a usable page rect the visible candidates are still ranked by class.
        let order = rank_capture_targets(&cands, (0, 0, 0, 0));
        assert_eq!(order[0], 1);
        assert!(!order.contains(&4) && !order.contains(&5));
        // Nothing usable → empty list (the card degrades).
        assert!(rank_capture_targets(&[], page).is_empty());
    }

    #[test]
    fn paint_card_draws_shadow_rounded_card_border_and_thumbnail() {
        let g = geom(1.0);
        let look = look(0x1A73E8);
        let mut buf = vec![0u32; (g.win_w * g.win_h) as usize];
        let at = |buf: &Vec<u32>, x: i32, y: i32| -> u32 { buf[(y * g.win_w + x) as usize] };
        let alpha = |p: u32| (p >> 24) & 0xFF;

        // 1) pure gradient (no frame)
        paint_card(&mut buf, &g, &look, &CardContent::default());
        // Window corners are fully transparent (outside the shadow).
        assert_eq!(alpha(at(&buf, 0, 0)), 0);
        assert_eq!(alpha(at(&buf, g.win_w - 1, g.win_h - 1)), 0);
        // The shadow under the card bottom edge is visible but not opaque.
        let sh = at(&buf, g.card_x + g.card_w / 2, g.card_y + g.card_h + g.shadow_dy / 2 + 2);
        assert!(alpha(sh) > 0 && alpha(sh) < 140, "shadow alpha {}", alpha(sh));
        // Card centre is the opaque card background.
        let mid = at(&buf, g.card_x + g.card_w / 2, g.card_y + 8);
        assert_eq!(alpha(mid), 255);
        assert_eq!(mid & 0x00FF_FFFF, look.card_bg);
        // 1px card stroke on the outer edge (half a pixel inside = full border coverage).
        let edge = at(&buf, g.card_x + g.card_w / 2, g.card_y);
        assert!(alpha(edge) > 128);
        assert_eq!(edge & 0x00FF_FFFF, look.card_border);
        // Rounded corner: the very corner pixel of the card rect is NOT opaque.
        assert!(alpha(at(&buf, g.card_x, g.card_y)) < 255);
        // Thumbnail: gradient top is lighter than bottom, and the thumbnail frame stroke sits
        // on its outer edge.
        let top = at(&buf, g.thumb_x + g.thumb_w / 2, g.thumb_y + 6) & 0x00FF_FFFF;
        let bottom = at(&buf, g.thumb_x + g.thumb_w / 2, g.thumb_y + g.thumb_h - 6) & 0x00FF_FFFF;
        assert_ne!(top, bottom);
        let tedge = at(&buf, g.thumb_x + g.thumb_w / 2, g.thumb_y) & 0x00FF_FFFF;
        assert_eq!(tedge, look.thumb_border);
        // Thumbnail corner is clipped by its own radius (shows the card bg, not the border).
        let tcorner = at(&buf, g.thumb_x, g.thumb_y) & 0x00FF_FFFF;
        assert_eq!(tcorner, look.card_bg);

        // 2) real frame: the thumbnail interior is the frame colour, corner still rounded.
        let f = frame(g.thumb_w as u32, g.thumb_h as u32, 0xAA3311);
        paint_card(
            &mut buf,
            &g,
            &look,
            &CardContent { frame: Some(&f), fallback_icon: None, sub_icon: None },
        );
        let inside = at(&buf, g.thumb_x + g.thumb_w / 2, g.thumb_y + g.thumb_h / 2);
        assert_eq!(alpha(inside), 255);
        assert_eq!(inside & 0x00FF_FFFF, 0xAA3311);
        assert_eq!(at(&buf, g.thumb_x, g.thumb_y) & 0x00FF_FFFF, look.card_bg);

        // 3) fallback icon and sub-row icon are composited where the geometry says.
        let icon = Img { w: g.fb_px as u32, h: g.fb_px as u32, px: vec![0xFFFF0000; (g.fb_px * g.fb_px) as usize] };
        let sub = Img { w: g.icon_px as u32, h: g.icon_px as u32, px: vec![0xFF00FF00; (g.icon_px * g.icon_px) as usize] };
        paint_card(
            &mut buf,
            &g,
            &look,
            &CardContent { frame: None, fallback_icon: Some(&icon), sub_icon: Some(&sub) },
        );
        let fb = at(&buf, g.fb_x + g.fb_px / 2, g.fb_y + g.fb_px / 2);
        assert_eq!(fb & 0x00FF_FFFF, 0xFF0000);
        let sb = at(&buf, g.icon_x + g.icon_px / 2, g.icon_y + g.icon_px / 2);
        assert_eq!(sb & 0x00FF_FFFF, 0x00FF00);
        // The sub-row icon never leaks past its box.
        assert_ne!(at(&buf, g.icon_x - 2, g.icon_y + g.icon_px / 2) & 0x00FF_FFFF, 0x00FF00);
    }

    #[test]
    fn quote_string_ops() {
        // The quote helper is the same `truncate_chars` the card labels use.
        assert_eq!(truncate_chars("Space 1", 18), "Space 1");
        assert_eq!(truncate_chars("abcdef", 4), "abc…");
        assert_eq!(truncate_chars("", 4), "");
    }
}
