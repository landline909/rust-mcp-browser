"""Generate the dark-theme variants of the RMB shell chrome icons.

Every icon in `shell/src/icons/` is a monochrome glyph drawn in one exact RGB colour on a
transparent canvas. The dark palette swaps that ink colour and keeps the alpha channel:

    1f1f1f -> e8eaed   (INK:  nav / toolbar / tab glyphs)
    5f6368 -> 9aa0a6   (GRAY: secondary glyphs)
    8a8f98 -> 80868b   (LIGHT: faint chrome glyph)

Blue / red / white keep their colours in both themes and get no variant.

Output: `<glyph>_<newhex>_<size>.png` written next to the original; existing files are never
modified or deleted (0.7.11 icons stay byte-identical).

A handful of source icons (`e710_8a8f98_24`, `e774_5f6368_12`, `e74f_*`, `e767_*`) carry
anti-alias RGB noise up to +-16 from their drawing pipeline instead of one flat colour. An
exact-only replace would leave 70-95% of their pixels in the old colour (blotchy on a dark
background), so a pixel counts as ink when every channel is within TOLERANCE of the source
ink; its RGB is replaced and its alpha is kept as-is. Everything else is left untouched.

Run:  python shell/tools/tint_icons_dark.py
"""
import os
import re
import sys

from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
SRC = os.path.normpath(os.path.join(HERE, "..", "src", "icons"))

# source ink -> dark ink
MAP = {
    "1f1f1f": "e8eaed",
    "5f6368": "9aa0a6",
    "8a8f98": "80868b",
}
TOLERANCE = 16

NAME_RE = re.compile(r"^([0-9a-z]+)_([0-9a-f]{6})_(\d+)\.png$")


def hex_rgb(h):
    return tuple(int(h[i : i + 2], 16) for i in (0, 2, 4))


def tint(src_path, dst_path, old_rgb, new_rgb, tol):
    """Replace every pixel whose RGB is `old_rgb` (+-tol per channel) with `new_rgb`."""
    im = Image.open(src_path).convert("RGBA")
    # Pillow >= 12 deprecates getdata(); older releases only have getdata().
    pixels = (
        im.get_flattened_data()
        if hasattr(im, "get_flattened_data")
        else im.getdata()
    )
    px = list(pixels)
    changed = 0
    out = []
    for r, g, b, a in px:
        if (r, g, b) == old_rgb or (
            abs(r - old_rgb[0]) <= tol
            and abs(g - old_rgb[1]) <= tol
            and abs(b - old_rgb[2]) <= tol
        ):
            out.append((new_rgb[0], new_rgb[1], new_rgb[2], a))
            changed += 1
        else:
            out.append((r, g, b, a))
    res = Image.new("RGBA", im.size)
    res.putdata(out)
    res.save(dst_path, optimize=True)
    return changed, len(px)


def main():
    if not os.path.isdir(SRC):
        print("missing icon dir:", SRC, file=sys.stderr)
        return 1
    made = 0
    skipped = 0
    for name in sorted(os.listdir(SRC)):
        m = NAME_RE.match(name)
        if not m:
            continue
        glyph, color, size = m.groups()
        new_color = MAP.get(color)
        if not new_color:
            continue
        src_path = os.path.join(SRC, name)
        dst_name = f"{glyph}_{new_color}_{size}.png"
        dst_path = os.path.join(SRC, dst_name)
        if os.path.exists(dst_path):
            skipped += 1
            continue
        changed, total = tint(
            src_path, dst_path, hex_rgb(color), hex_rgb(new_color), TOLERANCE
        )
        made += 1
        print(
            f"{name} -> {dst_name}  ink {color}->{new_color}  pixels {changed}/{total}"
        )
    print(f"generated {made}, already present {skipped}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
