"""Generate the RMB shell's chrome icon set (2x PNGs) from vector definitions.

Run:  python shell/tools/gen_icons.py
Writes into shell/src/icons/ (filenames keep the historical glyph ids used by main.rs).
"""
# DEPRECATED (2026-12): shell chrome icons are now sourced from
# D:/AI/workbuddy/电脑/画牛/图标/rmb-按钮 (svg/ + make_dropin.py). Do NOT run.
import math
import os
from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.normpath(os.path.join(HERE, "..", "src", "icons"))

ICON_GRAY = (0x5F, 0x63, 0x68, 255)
ICON_DARK = (0x1F, 0x1F, 0x1F, 255)
ICON_WHITE = (255, 255, 255, 255)
ICON_BLUE = (0x1A, 0x73, 0xE8, 255)
ICON_RED = (0xC4, 0x2B, 0x1C, 255)
ICON_LIGHT = (0x8A, 0x8F, 0x98, 255)


class Pen:
    """Draws in DIP coordinates onto a supersampled RGBA canvas."""

    def __init__(self, w_dip, h_dip, factor=2, ss=16):
        self.w_dip, self.h_dip = w_dip, h_dip
        self.factor, self.ss = factor, ss
        self.scale = factor * ss
        self.img = Image.new("RGBA", (w_dip * self.scale, h_dip * self.scale), (0, 0, 0, 0))
        self.d = ImageDraw.Draw(self.img)

    def _p(self, pts):
        return [(x * self.scale, y * self.scale) for x, y in pts]

    def _w(self, w):
        return max(1, int(round(w * self.scale)))

    def line(self, pts, w, color, cap=True):
        p = self._p(pts)
        self.d.line(p, fill=color, width=self._w(w), joint="curve")
        r = w * self.scale / 2.0
        if cap:
            for x, y in p:
                self.d.ellipse([x - r, y - r, x + r, y + r], fill=color)
        else:
            # still round the inner joins
            for x, y in p[1:-1]:
                self.d.ellipse([x - r, y - r, x + r, y + r], fill=color)

    def poly(self, pts, w, color):
        self.line(list(pts) + [pts[0]], w, color)

    def circle(self, cx, cy, r, w, color):
        p = [(cx - r) * self.scale, (cy - r) * self.scale, (cx + r) * self.scale, (cy + r) * self.scale]
        self.d.ellipse(p, outline=color, width=self._w(w))

    def disc(self, cx, cy, r, color):
        p = [(cx - r) * self.scale, (cy - r) * self.scale, (cx + r) * self.scale, (cy + r) * self.scale]
        self.d.ellipse(p, fill=color)

    def rrect(self, x0, y0, x1, y1, r, w, color):
        p = [x0 * self.scale, y0 * self.scale, x1 * self.scale, y1 * self.scale]
        self.d.rounded_rectangle(p, radius=r * self.scale, outline=color, width=self._w(w))

    def rfill(self, x0, y0, x1, y1, r, color):
        p = [x0 * self.scale, y0 * self.scale, x1 * self.scale, y1 * self.scale]
        self.d.rounded_rectangle(p, radius=r * self.scale, fill=color)

    def arc(self, cx, cy, r, start, end, w, color, caps=True):
        box = [(cx - r) * self.scale, (cy - r) * self.scale, (cx + r) * self.scale, (cy + r) * self.scale]
        self.d.arc(box, start, end, fill=color, width=self._w(w))
        if caps:
            for ang in (start, end):
                a = math.radians(ang)
                self.disc(cx + r * math.cos(a), cy + r * math.sin(a), w / 2.0, color)

    def save(self, name):
        target = (self.w_dip * self.factor, self.h_dip * self.factor)
        out = self.img.resize(target, Image.LANCZOS)
        out.save(os.path.join(OUT, name), optimize=True)
        return os.path.join(OUT, name)


def star_points(cx, cy, ro, ri, rot=-90):
    pts = []
    for i in range(10):
        a = math.radians(rot + i * 36)
        r = ro if i % 2 == 0 else ri
        pts.append((cx + r * math.cos(a), cy + r * math.sin(a)))
    return pts


def icon_chevron(color):
    p = Pen(22, 22)
    p.line([(6.6, 9.1), (11.0, 13.5), (15.4, 9.1)], 1.55, color)
    return p


def icon_close(color):
    p = Pen(22, 22)
    p.line([(6.7, 6.7), (15.3, 15.3)], 1.4, color)
    p.line([(15.3, 6.7), (6.7, 15.3)], 1.4, color)
    return p


def icon_min(color):
    p = Pen(22, 22)
    p.line([(6.4, 11.0), (15.6, 11.0)], 1.35, color)
    return p


def icon_max(color):
    p = Pen(22, 22)
    p.rrect(6.4, 6.4, 15.6, 15.6, 2.5, 1.35, color)
    return p


def icon_restore(color):
    p = Pen(22, 22)
    # back window (top-right corner path)
    p.line([(8.7, 6.3), (13.8, 6.3)], 1.3, color)
    p.arc(13.8, 8.3, 2.0, -90, 0, 1.3, color, caps=False)
    p.line([(15.8, 8.3), (15.8, 13.0)], 1.3, color)
    # front window
    p.rrect(6.2, 8.7, 13.1, 15.6, 1.9, 1.3, color)
    return p


def icon_back(color):
    p = Pen(22, 22)
    p.line([(15.4, 11.0), (6.8, 11.0)], 1.55, color)
    p.line([(10.4, 7.4), (6.8, 11.0), (10.4, 14.6)], 1.55, color)
    return p


def icon_forward(color):
    p = Pen(22, 22)
    p.line([(6.6, 11.0), (15.2, 11.0)], 1.55, color)
    p.line([(11.6, 7.4), (15.2, 11.0), (11.6, 14.6)], 1.55, color)
    return p


def icon_reload(color):
    p = Pen(22, 22)
    cx, cy, r = 11.0, 11.0, 5.35
    start, end = -52.0, 233.0
    p.arc(cx, cy, r, start, end, 1.5, color, caps=False)
    a = math.radians(start)
    ex, ey = cx + r * math.cos(a), cy + r * math.sin(a)
    tx, ty = -math.sin(a), math.cos(a)  # clockwise tangent
    nx, ny = ty, -tx                  # outward normal
    tip = (ex + tx * 2.1, ey + ty * 2.1)
    base1 = (ex - tx * 1.2 + nx * 2.15, ey - ty * 1.2 + ny * 2.15)
    base2 = (ex - tx * 1.2 - nx * 2.15, ey - ty * 1.2 - ny * 2.15)
    p.d.polygon(p._p([tip, base1, base2]), fill=color)
    return p


def icon_star(color, filled=False):
    p = Pen(22, 22)
    pts = star_points(11.0, 11.55, 6.1, 2.75)
    if filled:
        p.d.polygon(p._p(pts), fill=color)
    else:
        p.poly(pts, 1.45, color)
    return p


def icon_key(color):
    p = Pen(22, 22)
    cx, cy, r = 7.9, 14.1, 2.75
    p.circle(cx, cy, r, 1.5, color)
    # shaft up-right at 45 degrees
    d = 0.70710678
    sx, sy = cx + d * r, cy - d * r
    ex, ey = 16.6, 5.4
    p.line([(sx, sy), (ex, ey)], 1.5, color)
    # teeth pointing down-right
    t1x, t1y = 13.55, 8.45
    p.line([(t1x, t1y), (15.25, 10.15)], 1.45, color)
    t2x, t2y = 15.25, 6.75
    p.line([(t2x, t2y), (16.95, 8.45)], 1.45, color)
    return p


def icon_download(color):
    p = Pen(22, 22)
    p.line([(11.0, 5.6), (11.0, 13.5)], 1.5, color)
    p.line([(7.8, 10.4), (11.0, 13.6), (14.2, 10.4)], 1.5, color)
    p.line([(6.1, 14.9), (6.1, 16.3), (15.9, 16.3), (15.9, 14.9)], 1.5, color)
    return p


def icon_grid(color):
    p = Pen(22, 22)
    s, gap = 5.2, 2.2
    start = (22.0 - (s * 2 + gap)) / 2.0
    for r in range(2):
        for c in range(2):
            x0 = start + c * (s + gap)
            y0 = start + r * (s + gap)
            p.rfill(x0, y0, x0 + s, y0 + s, 1.65, color)
    return p


def icon_plus_24(color):
    p = Pen(32, 32)
    p.line([(16.0, 9.4), (16.0, 22.6)], 1.9, color)
    p.line([(9.4, 16.0), (22.6, 16.0)], 1.9, color)
    return p


def icon_globe(color):
    p = Pen(16, 16)
    cx, cy, r = 8.0, 8.0, 5.2
    p.circle(cx, cy, r, 1.25, color)
    # meridian ellipse
    box = [(cx - 2.3) * p.scale, (cy - r) * p.scale, (cx + 2.3) * p.scale, (cy + r) * p.scale]
    p.d.ellipse(box, outline=color, width=max(1, round(1.15 * p.scale)))
    p.line([(cx - r + 0.15, cy), (cx + r - 0.15, cy)], 1.15, color, cap=False)
    return p


def build():
    os.makedirs(OUT, exist_ok=True)
    def put(pen, name):
        pen.save(name)
    put(icon_chevron(ICON_GRAY), "e70d_5f6368_16.png")
    put(icon_chevron(ICON_DARK), "e70d_1f1f1f_16.png")
    put(icon_chevron(ICON_DARK), "e70e_1f1f1f_16.png")
    put(icon_close(ICON_GRAY), "e8bb_5f6368_16.png")
    put(icon_close(ICON_RED), "e8bb_c42b1c_16.png")
    put(icon_close(ICON_WHITE), "e8bb_ffffff_16.png")
    put(icon_back(ICON_GRAY), "e72b_5f6368_16.png")
    put(icon_back(ICON_DARK), "e72b_1f1f1f_16.png")
    put(icon_forward(ICON_GRAY), "e72a_5f6368_16.png")
    put(icon_forward(ICON_DARK), "e72a_1f1f1f_16.png")
    put(icon_reload(ICON_GRAY), "e72c_5f6368_16.png")
    put(icon_reload(ICON_DARK), "e72c_1f1f1f_16.png")
    put(icon_star(ICON_DARK, False), "e734_1f1f1f_16.png")
    put(icon_star(ICON_BLUE, True), "e735_1a73e8_16.png")
    put(icon_key(ICON_GRAY), "e8d7_5f6368_16.png")
    put(icon_key(ICON_DARK), "e8d7_1f1f1f_16.png")
    put(icon_download(ICON_GRAY), "e896_5f6368_16.png")
    put(icon_download(ICON_DARK), "e896_1f1f1f_16.png")
    put(icon_grid(ICON_GRAY), "e8a9_5f6368_16.png")
    put(icon_grid(ICON_DARK), "e8a9_1f1f1f_16.png")
    put(icon_min(ICON_GRAY), "e921_5f6368_16.png")
    put(icon_min(ICON_DARK), "e921_1f1f1f_16.png")
    put(icon_max(ICON_GRAY), "e922_5f6368_16.png")
    put(icon_max(ICON_DARK), "e922_1f1f1f_16.png")
    put(icon_restore(ICON_GRAY), "e923_5f6368_16.png")
    put(icon_restore(ICON_DARK), "e923_1f1f1f_16.png")
    put(icon_plus_24(ICON_LIGHT), "e710_8a8f98_24.png")
    put(icon_globe(ICON_GRAY), "e774_5f6368_12.png")
    print("icons written to", OUT)


if __name__ == "__main__":
    build()
