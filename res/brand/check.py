#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""开发期自检：把 SVG 出口与光栅出口渲染到同一尺寸并比对，顺带出预览图。

两条出口共用 `nearbrand.py` 的同一份几何与字体度量，因此除边缘抗锯齿外应逐像素一致。
不一致就说明有一边的变换/度量写错了——这是唯一能在没有矢量工具的本机抓到那种错的办法。
"""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import numpy as np
from PIL import Image

import nearbrand as nb
import svgcheck

OUT = sys.argv[1] if len(sys.argv) > 1 else r"D:\tmp\brandprev"


def flatten(im, bg):
    """合成到同一底色再比——SVG 出口带白/深底矩形，光栅出口默认透明。"""
    base = Image.new("RGBA", im.size, bg)
    base.alpha_composite(im.convert("RGBA"))
    return base.convert("RGB")


def compare(name, svg, raster, bg):
    a = svgcheck.render(svg, size=raster.width, supersample=2).convert("RGBA")
    b = raster.convert("RGBA")
    diff = np.abs(np.asarray(flatten(a, bg), dtype=int) - np.asarray(flatten(b, bg), dtype=int))
    bad = (diff.max(axis=2) > 48).mean() * 100
    canvas = Image.new("RGBA", (a.width, a.height * 2 + 20), bg)
    canvas.alpha_composite(a, (0, 0))
    canvas.alpha_composite(b, (0, a.height + 20))
    canvas.convert("RGB").save(os.path.join(OUT, "twoway_%s.png" % name))
    print("%-18s 尺寸=%s  最大差=%3d  平均差=%5.2f  明显差异像素=%6.3f%%"
          % (name, a.size, diff.max(), diff.mean(), bad))
    return bad


def main():
    os.makedirs(OUT, exist_ok=True)
    worst = 0.0
    for theme, bg in (("light", (255, 255, 255, 255)), ("dark", (15, 26, 46, 255))):
        worst = max(worst, compare("wordmark_" + theme,
                                   nb.svg_wordmark(theme),
                                   nb.render_wordmark_png(1000, theme=theme, ss=2),
                                   bg))
    # App 图标：SVG 与光栅（规格尺寸，无小尺寸光学修正）
    icon_svg = nb.svg_app_icon()
    worst = max(worst, compare("icon_1024", icon_svg,
                               nb.render_app_icon(1024, seam=nb.ICON_SEAM),
                               (255, 255, 255, 255)))
    open(os.path.join(OUT, "icon.svg"), "w", encoding="utf-8").write(icon_svg)
    print("\n最差明显差异像素占比：%.3f%%" % worst)
    return 0 if worst < 0.5 else 1


if __name__ == "__main__":
    sys.exit(main())
