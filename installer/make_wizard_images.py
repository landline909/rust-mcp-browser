# -*- coding: utf-8 -*-
"""Compose the NSIS wizard bitmaps (wizard-banner.bmp 164x314, wizard-header.bmp 150x57)
from the app icon (shell/icon/rmb-256.png).

Run from anywhere:  python make_wizard_images.py
"""
import os
import numpy as np
from PIL import Image, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
ICON = os.path.join(HERE, "..", "shell", "icon", "rmb-256.png")
STOPS = [(0.0, (0x0F, 0x1A, 0x5A)), (0.52, (0x26, 0x34, 0xDC)), (1.0, (0x6A, 0x1F, 0xD8))]
F_BOLD = r"C:/Windows/Fonts/segoeuib.ttf"
F_SEMI = r"C:/Windows/Fonts/seguisb.ttf"
F_CN = r"C:/Windows/Fonts/msyh.ttc"


def grad(w, h):
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    t = (xx / (w - 1) + yy / (h - 1)) / 2.0
    out = np.zeros((h, w, 3), np.float32)
    for i in range(len(STOPS) - 1):
        t0, c0 = STOPS[i]
        t1, c1 = STOPS[i + 1]
        m = (t >= t0) & (t <= t1)
        f = ((t[m] - t0) / (t1 - t0))[:, None]
        out[m] = np.array(c0, np.float32) + (np.array(c1, np.float32) - np.array(c0, np.float32)) * f
    return Image.fromarray(out.astype(np.uint8), "RGB")


def banner():
    w, h = 164, 314
    im = grad(w, h).convert("RGBA")
    icon = Image.open(ICON).convert("RGBA").resize((94, 94), Image.LANCZOS)
    im.alpha_composite(icon, ((w - 94) // 2, 34))
    d = ImageDraw.Draw(im)
    f_title = ImageFont.truetype(F_BOLD, 20)
    f_sub = ImageFont.truetype(F_CN, 10)
    d.text((w / 2, 172), "RMB Browser", font=f_title, fill=(255, 255, 255, 255), anchor="mm")
    d.text((w / 2, 199), "无广告 · 无痕 · 多空间", font=f_sub, fill=(214, 222, 255, 255), anchor="mm")
    d.rectangle([w / 2 - 26, 222, w / 2 + 26, 224], fill=(255, 255, 255, 230))
    d.text((w / 2, 246), "自研内核 · 默认本地", font=f_sub, fill=(186, 196, 245, 255), anchor="mm")
    im.convert("RGB").save(os.path.join(HERE, "wizard-banner.bmp"))


def header():
    w, h = 150, 57
    im = grad(w, h).convert("RGBA")
    icon = Image.open(ICON).convert("RGBA").resize((40, 40), Image.LANCZOS)
    im.alpha_composite(icon, (7, (h - 40) // 2))
    d = ImageDraw.Draw(im)
    f1 = ImageFont.truetype(F_BOLD, 15)
    f2 = ImageFont.truetype(F_SEMI, 12)
    d.text((54, 20), "RMB", font=f1, fill=(255, 255, 255, 255), anchor="lm")
    d.text((54, 38), "Browser", font=f2, fill=(222, 228, 255, 255), anchor="lm")
    im.convert("RGB").save(os.path.join(HERE, "wizard-header.bmp"))


if __name__ == "__main__":
    banner()
    header()
    print("done")
