# -*- coding: utf-8 -*-
"""Application icon for RMB Browser.

Source of truth: `rmb-source.png` (1024x1024 RGBA, opaque rounded tile with
transparent corners): blue tile, white bull, faint "RMB" lettering behind.

This script only downsamples that master into the sizes Windows needs:
  rmb.ico             16/20/24/32/40/48/64/128/256
  rmb-256.png         256 preview (installer wizard / site logo)
  rmb-32.png / rmb-16.png

Run:  python make_icon.py   (needs Pillow)
"""
import os

from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.join(HERE, "rmb-source.png")
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]


def main():
    im = Image.open(SOURCE).convert("RGBA")
    if im.size != (1024, 1024):
        im = im.resize((1024, 1024), Image.LANCZOS)
    frames = [im.resize((s, s), Image.LANCZOS) for s in ICO_SIZES]
    frames[-1].save(
        os.path.join(HERE, "rmb.ico"),
        format="ICO",
        sizes=[(s, s) for s in ICO_SIZES],
        append_images=frames[:-1],
    )
    for s in (256, 32, 16):
        im.resize((s, s), Image.LANCZOS).save(os.path.join(HERE, "rmb-%d.png" % s))
    print("icon written:", ", ".join(str(s) for s in ICO_SIZES))


if __name__ == "__main__":
    main()
