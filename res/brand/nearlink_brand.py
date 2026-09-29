#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""nearLink 品牌资产 —— 直接参照 NearDesk 的设计，只换右砖那个词。

用户定调（2026-09-21 原话）：**「参照NearDesk设计NearLink不就好了」**。
所以这里不新设任何几何、配色、字号、青色落点：主标与方形图标**逐值复用**
`nearbrand.py` 里那套焊死的规格，唯一改动是右砖的词 ``Desk`` → ``Link``。

青色照旧落在规格三选一里的「右砖文字」——NearDesk 是 ``Desk`` 青、nearLink 是 ``Link`` 青，
同一个位置、同一个语义（"被点亮的那一半"）。两个产品的标志因此一眼能看出是一个家族。

本模块只是 `nearbrand` 的一层薄封装，不含任何自己的几何常量。
"""

from __future__ import annotations

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import nearbrand as nb

NEARLINK_REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)),
                                             "..", "..", "..", "nearLink"))

# 唯一的差别：右砖的词。左砖（近端、白色）两个产品都是 "near"。
NL_FRONT_TEXT, NL_BACK_TEXT = "near", "Link"
NL_TEXTS = (NL_FRONT_TEXT, NL_BACK_TEXT)


def svg_logo(theme: str = "light") -> str:
    """nearLink 横版主标 —— 与 NearDesk 主标逐值相同，只换右砖的词。"""
    return nb.svg_wordmark(theme, texts=NL_TEXTS)


def svg_icon(*, comment: bool = True) -> str:
    """nearLink 方形图标 —— 与 NearDesk 的 App 图标逐值相同，只换署名。"""
    return nb.svg_app_icon(comment=comment, label="nearLink",
                           title="nearLink 方形图标（与 NearDesk 同族，仅署名不同）")


def render_icon(size: int):
    """nearLink 方形图标（RGBA）—— 走 NearDesk 的同一套渲染。"""
    return nb.render_app_icon(size)


if __name__ == "__main__":                                  # 手工出个预览
    import svgcheck

    out = sys.argv[1] if len(sys.argv) > 1 else r"D:\tmp\brandprev"
    os.makedirs(out, exist_ok=True)
    for name, svg in (("nearlink_logo_light", svg_logo("light")),
                      ("nearlink_logo_dark", svg_logo("dark")),
                      ("nearlink_icon", svg_icon())):
        svgcheck.render(svg, size=1000, supersample=2).save(os.path.join(out, name + ".png"))
        print("wrote", name)
