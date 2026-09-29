#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""视觉验收：把落位产物渲染成几张评审图（供人眼核对，不写任何平台资产）。

为什么需要它：本机没有矢量工具、headless 浏览器也不出图，任务09 因此把「渲染观感
未经人眼确认」列为未完成项。这个脚本不依赖那些工具——它直接读**已经落位的那批文件**
（.ico/.icns/.png/.svg），把它们摆在真实使用场景的底色上，一眼就能看出图标在任务栏、
托盘、商店位里到底是什么样。

    python preview.py [输出目录]
"""

from __future__ import annotations

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import numpy as np
from PIL import Image, ImageDraw, ImageFont

import nearbrand as nb
import svgcheck

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
NL_REPO = os.path.abspath(os.path.join(REPO, "..", "nearLink"))

LIGHT_UI = (246, 246, 248)      # 浅色界面底
DARK_UI = (30, 31, 34)          # 深色界面底（近 RustDesk 深色主题）
DARK_TASKBAR = (32, 32, 36)
LIGHT_TASKBAR = (243, 243, 243)
LABEL = (90, 90, 100)


def font(size=14):
    """评审图的标注要有中文——优先中文字体，拉丁字体只作兜底。"""
    for name in (r"C:\Windows\Fonts\msyh.ttc",        # 微软雅黑
                 r"C:\Windows\Fonts\NotoSansSC-VF.ttf",
                 "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                 "segoeui.ttf", "DejaVuSans.ttf"):
        try:
            f = ImageFont.truetype(name, size)
        except OSError:
            continue
        if hasattr(f, "set_variation_by_axes"):
            try:
                f.set_variation_by_axes([400])
            except Exception:                                  # noqa: BLE001
                pass
        return f
    return ImageFont.load_default()


def ico_frame(path, size):
    """从 .ico 里取指定档位——直接证明落位文件里真有这一档。"""
    im = Image.open(path)
    best = min(im.info.get("sizes", [(size, size)]), key=lambda s: abs(s[0] - size))
    im.size = best
    im.load()
    return im.convert("RGBA")


def cell(img, bg, zoom=1, pad=6):
    big = img.resize((img.width * zoom, img.height * zoom), Image.NEAREST) if zoom > 1 else img
    out = Image.new("RGBA", (big.width + 2 * pad, big.height + 2 * pad), bg + (255,))
    out.alpha_composite(big.convert("RGBA"), (pad, pad))
    return out


def grid(cells, cols, gap=8, bg=(255, 255, 255)):
    w = max(c.width for c in cells)
    h = max(c.height for c in cells)
    rows = (len(cells) + cols - 1) // cols
    out = Image.new("RGB", (cols * (w + gap) + gap, rows * (h + 26) + gap), bg)
    d = ImageDraw.Draw(out)
    f = font(13)
    for i, c in enumerate(cells):
        r, col = divmod(i, cols)
        x, y = gap + col * (w + gap), gap + r * (h + 26)
        out.paste(c, (x + (w - c.width) // 2, y))
    return out


def labeled(cells, cols, bg=(255, 255, 255), gap=8, cap_h=22):
    """带文字的网格。``cells`` 为 (说明, 图) 序列。

    每个格子的高度统一（= 最大图高 + 标题高），标题贴在**自己那张图**下面——
    第一版用统一行高算 y，大图会把小图的标题推歪，看到的图与说明就对不上了。
    """
    cells = [(cap, c[0] if isinstance(c, tuple) else c) for cap, c in cells]
    w = max(c.width for _, c in cells)
    h = max(c.height for _, c in cells)
    rows = (len(cells) + cols - 1) // cols
    out = Image.new("RGB", (cols * (w + gap) + gap, rows * (h + cap_h + gap) + gap), bg)
    d, f = ImageDraw.Draw(out), font(13)
    for i, (cap, c) in enumerate(cells):
        r, col = divmod(i, cols)
        x = gap + col * (w + gap)
        y = gap + r * (h + cap_h + gap)
        out.paste(c, (x + (w - c.width) // 2, y + (h - c.height) // 2))
        tw = d.textlength(cap, font=f)
        d.text((x + (w - tw) / 2, y + h + 4), cap, fill=LABEL, font=f)
    return out


def sheet_app_icon(out_dir):
    """任务栏/桌面/资源管理器：同一份 .ico 在各档尺寸、两种任务栏底色下。"""
    ico = os.path.join(REPO, "res", "icon.ico")
    cells = []
    for bg, tag in ((LIGHT_TASKBAR, "浅任务栏"), (DARK_TASKBAR, "深任务栏")):
        for size, zoom in ((16, 8), (24, 6), (32, 5), (48, 4), (256, 1)):
            cells.append((f"{size}px · {tag}", cell(ico_frame(ico, size), bg, zoom)))
    sheet = labeled(cells, 5)
    sheet.save(os.path.join(out_dir, "评审-1-图标各尺寸.png"))
    return sheet


def sheet_inapp(out_dir):
    """应用内 Logo：按 common.dart 的 300×60 约束等比摆（浅/深主题各一）。"""
    cells = []
    for theme, bg, name in (("light", LIGHT_UI, "logo_light.png"),
                            ("dark", DARK_UI, "logo_dark.png")):
        src = Image.open(os.path.join(REPO, "flutter", "assets", name)).convert("RGBA")
        for box_w, box_h, tag in ((300, 60, "1×"), (600, 120, "2×")):
            k = min(box_w / src.width, box_h / src.height)
            im = src.resize((max(1, int(src.width * k)), max(1, int(src.height * k))), Image.LANCZOS)
            cells.append((f"{name} · {tag}", cell(im, bg, 1, 10)))
    # 小图标位：loadIcon(30) / 标签栏 loadIcon(16)
    for size in (30, 16):
        for theme, bg in (("light", LIGHT_UI), ("dark", DARK_UI)):
            im = Image.open(os.path.join(REPO, "flutter", "assets", "icon.png")).convert("RGBA")
            im = im.resize((size, size), Image.LANCZOS)
            cells.append((f"icon.png {size}px · {theme}", cell(im, bg, 6 if size < 24 else 3, 10)))
    sheet = labeled(cells, 4, bg=(200, 200, 206))
    sheet.save(os.path.join(out_dir, "评审-2-应用内Logo.png"))
    return sheet


def sheet_platforms(out_dir):
    """各平台落位产物。"""
    a = os.path.join(REPO, "flutter", "android", "app", "src", "main", "res")
    cells = [
        ("Android 传统 (192)", cell(Image.open(os.path.join(a, "mipmap-xxxhdpi", "ic_launcher.png")).resize((200,200), Image.LANCZOS), LIGHT_TASKBAR)),
        ("Android 圆形 (192)", cell(Image.open(os.path.join(a, "mipmap-xxxhdpi", "ic_launcher_round.png")).resize((200,200), Image.LANCZOS), LIGHT_TASKBAR)),
        ("自适应前景 (432→200)", cell(Image.open(os.path.join(a, "mipmap-xxxhdpi", "ic_launcher_foreground.png")).resize((200, 200), Image.LANCZOS), (255, 255, 255))),
        ("通知栏 (96)", cell(Image.open(os.path.join(a, "mipmap-xxxhdpi", "ic_stat_logo.png")), DARK_UI)),
        ("iOS (1024→256)", cell(Image.open(os.path.join(
            REPO, "flutter", "ios", "Runner", "Assets.xcassets", "AppIcon.appiconset",
            "Icon-App-1024x1024@1x.png")).resize((200, 200), Image.LANCZOS), LIGHT_TASKBAR)),
        ("macOS (icns 512→200)", cell(ico_like_icns(os.path.join(REPO, "flutter", "macos", "Runner", "AppIcon.icns"), 512).resize((200, 200), Image.LANCZOS), (250, 250, 252))),
        ("macOS 托盘模板 (60)", cell(Image.open(os.path.join(REPO, "res", "mac-tray-dark-x2.png")), DARK_TASKBAR, 4)),
        ("Windows 托盘 (32)", cell(ico_frame(os.path.join(REPO, "res", "tray-icon.ico"), 32), DARK_TASKBAR, 4)),
    ]
    sheet = labeled(cells, 4, bg=(235, 235, 240))
    sheet.save(os.path.join(out_dir, "评审-3-各平台落位.png"))
    return sheet


def ico_like_icns(path, size):
    from PIL import ImageSequence

    im = Image.open(path)
    return im.convert("RGBA")


def sheet_nearlink(out_dir):
    """nearLink：图标 + 主标（两种主题）。"""
    cells = []
    icon = Image.open(os.path.join(NL_REPO, "assets", "icon-512.png")).convert("RGBA")
    for size, zoom, bg, tag in ((16, 8, LIGHT_TASKBAR, "16px 浅"), (32, 5, DARK_TASKBAR, "32px 深"),
                                (48, 4, LIGHT_TASKBAR, "48px 浅"), (256, 1, LIGHT_TASKBAR, "256px")):
        cells.append((tag, cell(icon.resize((size, size), Image.LANCZOS), bg, zoom)))
    sheet = labeled(cells, 4, bg=(235, 235, 240))
    sheet.save(os.path.join(out_dir, "评审-4-nearLink图标.png"))

    logos = []
    for theme, bg, name in (("light", (255, 255, 255), "logo.svg"),
                            ("dark", (15, 26, 46), "logo-dark.svg")):
        text = open(os.path.join(NL_REPO, "assets", name), encoding="utf-8").read()
        im = svgcheck.render(text, size=620, supersample=2).convert("RGBA")
        logos.append((name, cell(im, bg, 1, 12)))
    sheet = labeled(logos, 1, bg=(200, 200, 206))
    sheet.save(os.path.join(out_dir, "评审-5-nearLink主标.png"))
    return sheet


def main():
    out_dir = sys.argv[1] if len(sys.argv) > 1 else r"D:\tmp\brandprev\review"
    os.makedirs(out_dir, exist_ok=True)
    for fn in (sheet_app_icon, sheet_inapp, sheet_platforms, sheet_nearlink):
        sheet = fn(out_dir)
        print("  ", os.path.join(out_dir, os.path.basename(fn.__name__)), sheet.size)
    print("评审图已写入", out_dir)


if __name__ == "__main__":
    main()
