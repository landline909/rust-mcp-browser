# -*- coding: utf-8 -*-
"""Hand-drawn program icon for RMB Browser.

Design (0.7.6): monochrome ox monogram — lowercase "r" is the bull's head and
horn, lowercase "m" is the body and legs, one solid silhouette with
negative-space cuts (slanted eye, nostril). The mark is drawn in white on a
near-black rounded tile (black & white brand; reads on light and dark shells).

Everything is drawn from geometry at 2048px and downsampled, so the script has
no external assets: it writes multi-size rmb.ico (16..256) + rmb-256/32/16.png
(+ rmb-mark-white.png for the installer wizard / site).

Run:  python make_icon.py
"""
import math
import os

import numpy as np
from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
S = 2048            # supersampled canvas
TILE_R = 56 / 256.0  # corner radius as fraction of the tile
GLYPH_W = 0.82      # glyph bounding-box width as fraction of the tile
TILE_TOP = (0x17, 0x18, 0x20)
TILE_BOT = (0x05, 0x05, 0x08)
GLYPH = (255, 255, 255)


# ------------------------------------------------------------------ geometry
# Design space is the 320-unit canvas used by the ox-mark drafting script;
# every primitive is emitted as a polygon so no SVG rasteriser is needed.
def _bez(p0, p1, p2, p3, n=48):
    pts = []
    for i in range(n + 1):
        t = i / n
        mt = 1 - t
        pts.append((mt ** 3 * p0[0] + 3 * mt * mt * t * p1[0] + 3 * mt * t * t * p2[0] + t ** 3 * p3[0],
                    mt ** 3 * p0[1] + 3 * mt * mt * t * p1[1] + 3 * mt * t * t * p2[1] + t ** 3 * p3[1]))
    return pts


def _quad(p0, p1, p2, n=40):
    pts = []
    for i in range(n + 1):
        t = i / n
        mt = 1 - t
        pts.append((mt * mt * p0[0] + 2 * mt * t * p1[0] + t * t * p2[0],
                    mt * mt * p0[1] + 2 * mt * t * p1[1] + t * t * p2[1]))
    return pts


def _circle(cx, cy, r, n=96):
    return [(cx + r * math.cos(2 * math.pi * i / n), cy + r * math.sin(2 * math.pi * i / n)) for i in range(n)]


def _rrect(x, y, w, h, r=0.0, n=10):
    r = max(0.0, min(r, w / 2.0, h / 2.0))
    if r == 0:
        return [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
    pts = []
    for cx, cy, a0 in ((x + w - r, y + r, -90), (x + w - r, y + h - r, 0),
                       (x + r, y + h - r, 90), (x + r, y + r, 180)):
        for i in range(n + 1):
            a = math.radians(a0 + 90.0 * i / n)
            pts.append((cx + r * math.cos(a), cy + r * math.sin(a)))
    return pts


def _taper(curve, w0, w1, base_round=True):
    """Stroke a centreline with linearly tapering width w0->w1."""
    n = len(curve) - 1
    left, right = [], []
    for i, (x, y) in enumerate(curve):
        if i == 0:
            dx, dy = curve[1][0] - x, curve[1][1] - y
        elif i == n:
            dx, dy = x - curve[i - 1][0], y - curve[i - 1][1]
        else:
            dx, dy = curve[i + 1][0] - curve[i - 1][0], curve[i + 1][1] - curve[i - 1][1]
        L = math.hypot(dx, dy) or 1.0
        nx, ny = -dy / L, dx / L
        w = w0 + (w1 - w0) * i / n
        left.append((x + nx * w / 2.0, y + ny * w / 2.0))
        right.append((x - nx * w / 2.0, y - ny * w / 2.0))
    out = [left + right[::-1]]
    if base_round:
        out.append(_circle(curve[0][0], curve[0][1], w0 / 2.0))
    return out


def _leaf(p0, p1, bulge, w0, w1=2.0):
    mx, my = (p0[0] + p1[0]) / 2.0, (p0[1] + p1[1]) / 2.0
    dx, dy = p1[0] - p0[0], p1[1] - p0[1]
    c = (mx - dy * bulge, my + dx * bulge)
    return _taper(_quad(p0, c, p1), w0, w1)


def _arch(cx, cy, r_in, thick, n=48):
    """Upper half annulus (an arch of the m)."""
    r_out = r_in + thick
    pts = []
    for i in range(n + 1):                       # outer: left -> top -> right
        a = math.pi * (1.0 - i / n)
        pts.append((cx + r_out * math.cos(a), cy - r_out * math.sin(a)))
    for i in range(n + 1):                       # inner: right -> top -> left
        a = math.pi * i / n
        pts.append((cx + r_in * math.cos(a), cy - r_in * math.sin(a)))
    return pts


def _wedge(c, ang_deg, L, w0, w1):
    """Slanted slit polygon (negative-space cut)."""
    a = math.radians(ang_deg)
    dx, dy = math.cos(a), math.sin(a)
    nx, ny = -dy, dx
    p0 = (c[0] - dx * L / 2.0, c[1] - dy * L / 2.0)
    p1 = (c[0] + dx * L / 2.0, c[1] + dy * L / 2.0)
    return [(p0[0] + nx * w0 / 2.0, p0[1] + ny * w0 / 2.0),
            (p1[0] + nx * w1 / 2.0, p1[1] + ny * w1 / 2.0),
            (p1[0] - nx * w1 / 2.0, p1[1] - ny * w1 / 2.0),
            (p0[0] - nx * w0 / 2.0, p0[1] - ny * w0 / 2.0)]


def ox_mark():
    """The r4 ox: low head (r) with a long forward horn, humped body (m), whip tail.

    Returns (add_shapes, cut_shapes) in design coordinates (320 canvas).
    """
    add, cut = [], []
    hx, hy = 6.0, 0.0

    # ---- body = lowercase m: three legs + two arches, flat hoofs, a tick wider
    for x0 in (44.0, 108.0, 170.0):
        add.append(_rrect(x0, 140, 32, 86, r=9))
        add.append(_rrect(x0 - 2, 211, 36, 15, r=5))
    add.append(_arch(92, 152, 16, 32))            # rump arch
    add.append(_arch(155, 141, 15, 32))           # shoulder hump, higher

    # ---- tail: heavy whip, S-curve, flame tuft
    add += _taper(_bez((54, 128), (20, 124), (16, 92), (22, 56)), 26, 5.0)
    add += _leaf((21, 60), (44, 18), 0.16, 24, 1.6)

    # ---- head = lowercase r: face stem, lowered snout, one long blade horn
    H = lambda x, y: (x + hx, y + hy)
    add.append(_rrect(192 + hx, 88 + hy, 48, 92, r=10))
    add += _taper(_quad(H(218, 150), H(235, 169), H(252, 188)), 44, 23, base_round=True)
    add.append(_circle(252 + hx, 188 + hy, 11.5))
    add += _taper(_bez(H(220, 94), H(256, 98), H(286, 74), H(266, 20)), 42, 2.0, base_round=True)

    # ---- negative-space cuts: slanted eye, nostril
    cut.append(_wedge((224 + hx, 120 + hy), 21, 27, 8.6, 2.2))
    cut.append(_wedge((256 + hx, 190 + hy), 44, 14, 5.6, 1.5))
    return add, cut


# ------------------------------------------------------------------ raster
def glyph_mask(n, box_w):
    """Rasterise the white ox glyph into an L mask of n x n, box_w = glyph bbox width."""
    add, cut = ox_mark()
    xs = [p[0] for poly in add for p in poly]
    ys = [p[1] for poly in add for p in poly]
    x0, x1, y0, y1 = min(xs), max(xs), min(ys), max(ys)
    s = box_w / (x1 - x0)
    cx, cy = (x0 + x1) / 2.0, (y0 + y1) / 2.0
    T = lambda p: ((p[0] - cx) * s + n / 2.0, (p[1] - cy) * s + n / 2.0)

    m = Image.new("L", (n, n), 0)
    d = ImageDraw.Draw(m)
    for poly in add:
        d.polygon([T(p) for p in poly], fill=255)
    for poly in cut:
        d.polygon([T(p) for p in poly], fill=0)
    return m


def rounded_mask(n, radius):
    m = Image.new("L", (n, n), 0)
    ImageDraw.Draw(m).rounded_rectangle((0, 0, n - 1, n - 1), radius=radius, fill=255)
    return np.asarray(m, dtype=np.float32) / 255.0


def tile_canvas(n):
    """Near-black tile with a faint top-to-bottom gradient (RGB float)."""
    yy = np.linspace(0.0, 1.0, n, dtype=np.float32)[:, None]
    t = np.repeat(yy, n, axis=1)
    top = np.array(TILE_TOP, np.float32)
    bot = np.array(TILE_BOT, np.float32)
    return top + (bot - top) * t[..., None]


def build():
    n = S
    img = tile_canvas(n)
    g = np.asarray(glyph_mask(n, GLYPH_W * n), dtype=np.float32) / 255.0
    img = img * (1.0 - g[..., None]) + np.array(GLYPH, np.float32) * g[..., None]
    alpha = rounded_mask(n, int(round(TILE_R * n)))
    out = np.dstack([np.clip(img, 0, 255), alpha * 255.0]).astype(np.uint8)
    return Image.fromarray(out, "RGBA")


def mark_white(n=512):
    """White ox glyph on transparent, 92% of the canvas (wizard banner / site)."""
    g = glyph_mask(n, 0.92 * n)
    arr = np.zeros((n, n, 4), np.uint8)
    arr[..., 0:3] = 255
    arr[..., 3] = np.asarray(g, dtype=np.uint8)
    return Image.fromarray(arr, "RGBA")


def save_set(im, name):
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    frames = [im.resize((s, s), Image.LANCZOS) for s in sizes]
    ico = os.path.join(HERE, name + ".ico")
    frames[-1].save(ico, format="ICO", sizes=[(s, s) for s in sizes], append_images=frames[:-1])
    im.resize((256, 256), Image.LANCZOS).save(os.path.join(HERE, name + "-256.png"))
    for s in (32, 16):
        im.resize((s, s), Image.LANCZOS).save(os.path.join(HERE, name + "-%d.png" % s))


if __name__ == "__main__":
    import sys
    big = build()
    hi = big.resize((1024, 1024), Image.LANCZOS)
    if "--preview" in sys.argv:
        hi.save(os.path.join(HERE, "_preview.png"))
    save_set(hi, "rmb")
    mark_white(512).save(os.path.join(HERE, "rmb-mark-white.png"))
    print("done")
