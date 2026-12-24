# -*- coding: utf-8 -*-
"""Hand-drawn program icon for RMB Browser.

Design (0.7.5): indigo->violet squircle with a connected white "RM" wordmark
whose two verticals grow a pair of golden ox horns (the "牛" read), plus a
gold "B" pin badge bottom-right (buddy).

Everything is drawn from geometry at 2048px and downsampled, so the script has
no external assets: it writes multi-size rmb.ico (16..256) + rmb-256/32/16.png.

Run:  python make_icon.py
"""
import os
import numpy as np
from PIL import Image, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
S = 2048            # supersampled canvas
K = S / 1024.0      # design (1024) -> canvas

# ---- layout transform shared with the SVG brand mark (see site/index.html) ----
def T(x, y):
    """design coords (1024) -> supersampled canvas coords"""
    return (((x - 524.0) * 0.88 + 512.0) * K, ((y - 465.0) * 0.88 + 448.0) * K)

BG_STOPS = [(0.0, (0x0F, 0x1A, 0x5A)), (0.52, (0x26, 0x34, 0xDC)), (1.0, (0x6A, 0x1F, 0xD8))]
GLOW = ((0x6E, 0x8C, 0xFF), 0.30, (0.5, 0.3), 0.6)
GOLD_STOPS = [(0.0, (0xFF, 0xE5, 0x96)), (0.5, (0xFF, 0xC1, 0x3B)), (1.0, (0xFF, 0x86, 0x18))]
WHITE = (255, 255, 255)


def lerp_stops(stops, t):
    t = np.clip(t, 0.0, 1.0)
    out = np.zeros(t.shape + (3,), dtype=np.float32)
    for i in range(len(stops) - 1):
        t0, c0 = stops[i]
        t1, c1 = stops[i + 1]
        m = (t >= t0) & (t <= t1)
        f = ((t[m] - t0) / (t1 - t0))[:, None]
        out[m] = np.array(c0, np.float32) + (np.array(c1, np.float32) - np.array(c0, np.float32)) * f
    return out


def linear_grad(stops, n):
    yy, xx = np.mgrid[0:n, 0:n].astype(np.float32)
    t = (xx + yy) / (2.0 * (n - 1))
    return lerp_stops(stops, t)


def rounded_mask(n, radius):
    m = Image.new("L", (n, n), 0)
    ImageDraw.Draw(m).rounded_rectangle((0, 0, n - 1, n - 1), radius=radius, fill=255)
    return np.asarray(m, dtype=np.float32) / 255.0


def cubic(p0, p1, p2, p3, n=48):
    out = []
    for i in range(n + 1):
        t = i / n
        u = 1 - t
        x = u * u * u * p0[0] + 3 * u * u * t * p1[0] + 3 * u * t * t * p2[0] + t * t * t * p3[0]
        y = u * u * u * p0[1] + 3 * u * u * t * p1[1] + 3 * u * t * t * p2[1] + t * t * t * p3[1]
        out.append((x, y))
    return out


def stroke_poly(points, width):
    """Offset a polyline with miter joins and butt caps -> closed polygon.

    Matches SVG <path stroke-linejoin="miter" stroke-linecap="butt"> on a
    polyline, without relying on an SVG rasteriser.
    """
    h = width / 2.0
    n = len(points)
    segs = []
    for i in range(n - 1):
        dx = points[i + 1][0] - points[i][0]
        dy = points[i + 1][1] - points[i][1]
        L = (dx * dx + dy * dy) ** 0.5
        u = (dx / L, dy / L)
        segs.append((u, (-u[1], u[0])))
    left, right = [], []
    u0, n0 = segs[0]
    left.append((points[0][0] + n0[0] * h, points[0][1] + n0[1] * h))
    right.append((points[0][0] - n0[0] * h, points[0][1] - n0[1] * h))
    for i in range(1, n - 1):
        px, py = points[i]
        u1, n1 = segs[i - 1]
        u2, n2 = segs[i]
        cross = u1[0] * u2[1] - u1[1] * u2[0]
        for sgn, bucket in ((1.0, left), (-1.0, right)):
            a = (px + sgn * n1[0] * h, py + sgn * n1[1] * h)
            b = (px + sgn * n2[0] * h, py + sgn * n2[1] * h)
            if abs(cross) < 1e-9:
                bucket.append(a)
                continue
            rx, ry = b[0] - a[0], b[1] - a[1]
            # solve a + t*u1 = b + s*u2  ->  t = cross(r, u2) / cross(u1, u2)
            t = (rx * u2[1] - ry * u2[0]) / cross
            bucket.append((a[0] + t * u1[0], a[1] + t * u1[1]))
    ue, ne = segs[-1]
    left.append((points[-1][0] + ne[0] * h, points[-1][1] + ne[1] * h))
    right.append((points[-1][0] - ne[0] * h, points[-1][1] - ne[1] * h))
    return left + right[::-1]


def base_canvas():
    """gradient squircle background (RGB float)"""
    bg = linear_grad(BG_STOPS, S)
    yy, xx = np.mgrid[0:S, 0:S].astype(np.float32)
    gx, gy = GLOW[2][0] * S, GLOW[2][1] * S
    d = np.sqrt((xx - gx) ** 2 + (yy - gy) ** 2) / (GLOW[3] * S)
    a = np.clip(1.0 - d, 0.0, 1.0) * GLOW[1]
    bg = bg * (1.0 - a[..., None]) + np.array(GLOW[0], np.float32) * a[..., None]
    return bg


def build():
    n = S
    W = 94.0 * 0.88 * K          # stroke width on canvas
    img = base_canvas()

    # ---------- horns (gold gradient) ----------
    horns = Image.new("L", (n, n), 0)
    left = (
        cubic(T(118, 372), T(118, 300), T(100, 232), T(46, 166))
        + cubic(T(46, 166), T(124, 182), T(206, 246), T(212, 372))
    )
    right = (
        cubic(T(927, 372), T(927, 300), T(945, 232), T(999, 166))
        + cubic(T(999, 166), T(921, 182), T(839, 246), T(833, 372))
    )
    ImageDraw.Draw(horns).polygon(left, fill=255)
    ImageDraw.Draw(horns).polygon(right, fill=255)
    hm = np.asarray(horns, dtype=np.float32) / 255.0
    gold = linear_grad(GOLD_STOPS, n)
    img = img * (1.0 - hm[..., None]) + gold * hm[..., None]

    # ---------- white letters: R + M ----------
    A = Image.new("L", (n, n), 0)
    d = ImageDraw.Draw(A)

    # R stem
    d.line([T(165, 352), T(165, 752)], fill=255, width=int(round(W)))

    # R bowl = outer D minus inner counter (same geometry as stroked path
    #   M 165 400 H 320 A 100 100 0 0 1 320 600 H 165  with width 94)
    def D_outer():
        L = Image.new("L", (n, n), 0)
        dd = ImageDraw.Draw(L)
        cx, cy = T(320, 500)
        R = 147 * 0.88 * K
        for ya, yb in ((353, 447), (553, 647)):
            dd.rectangle([T(118, ya)[0], T(118, ya)[1], cx, T(118, yb)[1]], fill=255)
        dd.pieslice([cx - R, cy - R, cx + R, cy + R], start=-90, end=90, fill=255)
        return L

    A.paste(255, mask=D_outer())
    cx, cy = T(320, 500)
    Ri = 53 * 0.88 * K
    hole = Image.new("L", (n, n), 0)
    dh = ImageDraw.Draw(hole)
    dh.rectangle([T(212, 447)[0], T(212, 447)[1], cx, T(320, 553)[1]], fill=255)
    dh.pieslice([cx - Ri, cy - Ri, cx + Ri, cy + Ri], start=-90, end=90, fill=255)
    A = Image.composite(Image.new("L", (n, n), 0), A, hole)

    d = ImageDraw.Draw(A)
    # R leg
    leg = [T(*p) for p in stroke_poly([(322, 602), (436, 752)], 94.0)]
    d.polygon(leg, fill=255)
    # M (miter joins, flat shoulders once clipped at cap height)
    m_poly = [T(*p) for p in stroke_poly([(530, 752), (530, 400), (705, 636), (880, 400), (880, 752)], 94.0)]
    d.polygon(m_poly, fill=255)

    # clip letters to the cap-height / baseline band (flat top & bottom)
    cap_top = T(0, 353)[1]
    base_bot = T(0, 752)[1]
    band = Image.new("L", (n, n), 0)
    ImageDraw.Draw(band).rectangle([0, cap_top, n, base_bot], fill=255)
    A = Image.composite(A, Image.new("L", (n, n), 0), band)
    am = np.asarray(A, dtype=np.float32) / 255.0
    img = img * (1.0 - am[..., None]) + np.array(WHITE, np.float32) * am[..., None]

    # ---------- B pin badge (gold disc + dark indigo B) ----------
    Bd = Image.new("L", (n, n), 0)
    cx, cy, rad = 808.0 * K, 814.0 * K, 97.0 * K
    ImageDraw.Draw(Bd).ellipse([cx - rad, cy - rad, cx + rad, cy + rad], fill=255)
    bm = np.asarray(Bd, dtype=np.float32) / 255.0
    img = img * (1.0 - bm[..., None]) + gold * bm[..., None]

    # letter B
    Bt = Image.new("L", (n, n), 0)
    try:
        font = ImageFont.truetype(r"C:/Windows/Fonts/seguibl.ttf", int(round(124 * K)))
    except OSError:
        font = ImageFont.truetype(r"C:/Windows/Fonts/segoeuib.ttf", int(round(124 * K)))
    ImageDraw.Draw(Bt).text((808 * K, 816 * K), "B", font=font, fill=255, anchor="mm")
    tm = np.asarray(Bt, dtype=np.float32) / 255.0
    ink = np.array((0x17, 0x1F, 0x72), np.float32)
    img = img * (1.0 - tm[..., None]) + ink * tm[..., None]

    # ---------- squircle mask ----------
    alpha = rounded_mask(n, int(round(228 * K)))
    out = np.dstack([np.clip(img, 0, 255), alpha * 255.0]).astype(np.uint8)
    return Image.fromarray(out, "RGBA")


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
    print("done")
