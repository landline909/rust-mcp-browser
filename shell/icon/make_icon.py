# -*- coding: utf-8 -*-
"""Hand-drawn program icon for RMB Browser.

Draws a supersampled (1024px) squircle with a blue->violet diagonal gradient
(blue = normal mode, violet = incognito mode) and a white glyph, then writes
multi-size rmb.ico (16/20/24/32/40/48/64/128/256) + rmb-256.png / rmb-32.png.

Run:  python make_icon.py
"""
import os
from PIL import Image, ImageDraw, ImageFont, ImageFilter

HERE = os.path.dirname(os.path.abspath(__file__))
S = 1024
FONT_BLACK = r"C:/Windows/Fonts/seguibl.ttf"
FONT_BOLD = r"C:/Windows/Fonts/segoeuib.ttf"


def diagonal_gradient(size, c0, c1):
    small = Image.new("RGB", (64, 64))
    px = small.load()
    for y in range(64):
        for x in range(64):
            t = (x + y) / 126.0
            px[x, y] = tuple(int(round(a + (b - a) * t)) for a, b in zip(c0, c1))
    return small.resize((size, size), Image.BICUBIC)


def rounded_mask(size, radius):
    m = Image.new("L", (size, size), 0)
    ImageDraw.Draw(m).rounded_rectangle((0, 0, size - 1, size - 1), radius=radius, fill=255)
    return m


def variant_r(size=S):
    """Gradient squircle + white geometric 'R' + violet incognito dot."""
    img = diagonal_gradient(size, (26, 115, 232), (104, 66, 226)).convert("RGBA")
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    font = ImageFont.truetype(FONT_BLACK, int(size * 0.70))
    txt = "R"
    box = d.textbbox((0, 0), txt, font=font)
    tw, th = box[2] - box[0], box[3] - box[1]
    x = (size - tw) / 2 - box[0] - size * 0.045
    y = (size - th) / 2 - box[1] - size * 0.012
    # soft shadow under the letter for depth
    sh = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    ImageDraw.Draw(sh).text((x, y + size * 0.02), txt, font=font, fill=(20, 30, 80, 90))
    sh = sh.filter(ImageFilter.GaussianBlur(size * 0.022))
    layer = Image.alpha_composite(sh, layer)
    d = ImageDraw.Draw(layer)
    d.text((x, y), txt, font=font, fill=(255, 255, 255, 255))
    # incognito dot: white ring with violet core, bottom-right of the bowl
    cx, cy, r = size * 0.80, size * 0.755, size * 0.085
    d.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(255, 255, 255, 255))
    r2 = r * 0.56
    d.ellipse((cx - r2, cy - r2, cx + r2, cy + r2), fill=(123, 63, 228, 255))
    img = Image.alpha_composite(img, layer)
    return img


def variant_globe(size=S):
    """Gradient squircle + white globe ring (browser) + cursor arrow."""
    img = diagonal_gradient(size, (26, 115, 232), (104, 66, 226)).convert("RGBA")
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    c = size / 2
    R = size * 0.27
    w = int(size * 0.075)
    d.ellipse((c - R, c - R, c + R, c + R), outline=(255, 255, 255, 255), width=w)
    # meridian
    mx = R * 0.46
    d.ellipse((c - mx, c - R, c + mx, c + R), outline=(255, 255, 255, 255), width=w)
    # equator (clip to inner circle)
    eq = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    ImageDraw.Draw(eq).line((c - R, c, c + R, c), fill=(255, 255, 255, 255), width=w)
    mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(mask).ellipse((c - R + w * 0.5, c - R + w * 0.5, c + R - w * 0.5, c + R - w * 0.5), fill=255)
    eq.putalpha(Image.composite(eq.getchannel("A"), Image.new("L", (size, size), 0), mask))
    layer = Image.alpha_composite(layer, eq)
    # cursor arrow bottom-right
    d = ImageDraw.Draw(layer)
    s = size
    pts = [(s * 0.655, s * 0.605), (s * 0.655, s * 0.875), (s * 0.725, s * 0.805),
           (s * 0.775, s * 0.915), (s * 0.825, s * 0.89), (s * 0.775, s * 0.785),
           (s * 0.87, s * 0.785)]
    d.polygon(pts, fill=(255, 255, 255, 255))
    img = Image.alpha_composite(img, layer)
    return img


def finish(img, size=S):
    mask = rounded_mask(size, int(size * 0.225))
    out = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    out.paste(img, (0, 0), mask)
    return out


def save_set(img, name):
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    frames = [img.resize((s, s), Image.LANCZOS) for s in sizes]
    ico = os.path.join(HERE, name + ".ico")
    frames[-1].save(ico, format="ICO", sizes=[(s, s) for s in sizes], append_images=frames[:-1])
    img.resize((256, 256), Image.LANCZOS).save(os.path.join(HERE, name + "-256.png"))
    for s in (32, 16):
        img.resize((s, s), Image.LANCZOS).save(os.path.join(HERE, name + "-%d.png" % s))


if __name__ == "__main__":
    a = finish(variant_r())
    b = finish(variant_globe())
    # preview sheet: 256px each on light + dark + zoomed 32px
    sheet = Image.new("RGB", (256 * 2 + 60, 256 + 110), (240, 242, 245))
    sheet.paste(a.resize((256, 256), Image.LANCZOS), (20, 20), a.resize((256, 256), Image.LANCZOS))
    sheet.paste(b.resize((256, 256), Image.LANCZOS), (296, 20), b.resize((256, 256), Image.LANCZOS))
    dark = Image.new("RGB", (256 * 2 + 60, 100), (32, 33, 36))
    sheet.paste(dark, (0, 276))
    x = 24
    for fr in (48, 32, 24, 16):
        ia = a.resize((fr, fr), Image.LANCZOS)
        ib = b.resize((fr, fr), Image.LANCZOS)
        sheet.paste(ia, (x, 300), ia)
        sheet.paste(ib, (x + 280, 300), ib)
        x += fr + 18
    sheet.save(os.path.join(HERE, "_preview.png"))
    import sys
    which = sys.argv[1] if len(sys.argv) > 1 else None
    if which == "r":
        save_set(a, "rmb")
    elif which == "globe":
        save_set(b, "rmb")
    print("done")
