#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""NearDesk 品牌资产的单一真源：几何、色彩、字形轮廓。

设计依据：`需求/设计-品牌与命名.md` §三「终版品牌规格（焊死）」。
本模块供两个出口共用同一套数值：

* **SVG**（矢量：交付、印刷、网页、Linux 图标）——文字必须是转曲后的 ``<path>``，
  不留字体依赖（交付方没装字体时排版会静默改变，印刷厂也只要曲线文件）。
* **光栅**（各平台图标：exe / 窗口 / 任务栏 / 托盘 / 移动端）——按目标像素尺寸逐档
  超采样渲染，不依赖 Inkscape、ImageMagick 或 headless 浏览器（本机都没有）。

规格里焊死的量在下面以常量给出；任何资产都从这里取值，不允许在别处另写一份。

图形总纲（规格原话）：**两块纯圆角矩形瓷砖，几乎相触，中间一道缝。无底座、无支架、
无屏幕边框——它们不是显示器，是两张推到一起的桌子。**
"""

from __future__ import annotations

import io
import json
import os
import struct

# ─────────────────────────────────────────────────────────────────────────────
# 色彩：三色封顶
# ─────────────────────────────────────────────────────────────────────────────

NAVY = "#1B2A4A"       # 深海军蓝，主色（PANTONE 533 近似）
CYAN = "#00C2D1"       # 青，全局唯一强调色（PANTONE 305C 近似）
WHITE = "#FFFFFF"      # 缝隙与文字
DARKBG = "#0F1A2E"     # 仅暗色模式背景（品牌海军蓝的暗调，不是纯黑）

RGB = {
    NAVY: (27, 42, 74),
    CYAN: (0, 194, 209),
    WHITE: (255, 255, 255),
    DARKBG: (15, 26, 46),
}
CLEAR = (0, 0, 0, 0)


def rgba(color: str, alpha: int = 255):
    r, g, b = RGB[color.upper()]
    return (r, g, b, alpha)


# ─────────────────────────────────────────────────────────────────────────────
# 主标（横版双瓷砖）1300×400 —— 规格焊死值
# ─────────────────────────────────────────────────────────────────────────────

WM_W, WM_H = 1300, 400
TILE_W, TILE_H, TILE_RX = 540, 230, 32
SEAM = 14                      # 缝 = 一根笔画粗细 = 白描边宽（缩放时等比，不得并成一体）
WM_OVERLAP = 10                # 前砖压后砖 10：层叠必须有压，缝由白描边承担
WM_FRONT = (110, 140)          # 前砖（近端，本地）左上角
WM_BACK = (640, 84)            # 后砖（远端）左上角——上移 56 表达深度（遮挡+位移，不用真透视）
WM_SIZE = 130                  # 字号（拉丁）
WM_SIZE_CJK = 124              # 中文版字号：汉字单字近 1:1，同字号视觉重量更大，故降一档
WM_TRACK = -3.0                # 字距（负=收紧）
WM_WEIGHT = 600
WM_FRONT_TEXT = "near"
WM_BACK_TEXT = "Desk"

# ─────────────────────────────────────────────────────────────────────────────
# App 图标（方形 1024）—— 规格：双瓷砖改两块**竖向面板**铺满方形
# ─────────────────────────────────────────────────────────────────────────────
#
# 源文件 `素材/品牌矢量/App图标-方形.svg` 的几何可归约成一句话：
#     **前板的右缘 = 后板的左缘**，缝宽 = 白描边宽。
# 于是「加宽缝」只要把描边加粗——后板的左缘连同它自己的半条描边都被前板盖住，
# 不会露出来。三色分配：前板海军蓝、后板青、缝隙与描边白。
#
# 这里记的是**可见填充宽**（不是矩形宽）：描边会各吃掉半条缝宽。规格值是
#     前板可见 418/1024、后板可见 202/1024（后板大部分被前板压住）。
# 两个可见宽在所有尺寸上保持恒定——小尺寸只加宽缝，瓷砖本身不变形。

ICON = 1024
ICON_FRONT_X1 = 620 / ICON         # 前板右缘（缝所压的那条边，全图基准）
ICON_NAVY_W = 418 / ICON           # 前板可见填充宽
ICON_CYAN_W = 202 / ICON           # 后板可见填充宽
ICON_Y0, ICON_Y1 = 176 / ICON, 848 / ICON
ICON_TILE_RX = 56 / ICON
ICON_CARD_RX = 224 / ICON
ICON_SEAM = 26 / ICON              # 规格缝宽

# 小尺寸光学修正：缝在缩略时会糊成一体（16px 下规格缝只有 0.4px，读不出来）。
# 做法是**加宽缝而保持两块瓷砖的可见尺寸不变**——图形不是被放大，是间距变大。
MIN_SEAM_PX = 0.9                  # 缝至少要有这么宽才读得出一条线
MAX_SEAM = 0.11                    # 上限：再宽图形就顶到卡片边了


def seam_for(size: int, base: float) -> float:
    """返回该像素尺寸下应使用的缝宽（归一化到内容盒）。"""
    return max(base, min(MIN_SEAM_PX / size, MAX_SEAM))


def icon_tiles(box, seam: float, scale: float = 1.0):
    """按 App 图标几何算出两个面板的像素矩形。

    ``box`` 为 (l, t, r, b) 的正方形内容盒；``seam`` 为归一化缝宽。
    返回 ``(front, back, stroke, radius)``。前板必须**后画**（压在后板之上）。
    """
    l, t, r, b = box
    side = r - l
    cx, cy = (l + r) / 2.0, (t + b) / 2.0

    def px(nx):
        return cx + (nx - 0.5) * side * scale

    def py(ny):
        return cy + (ny - 0.5) * side * scale

    fx1 = ICON_FRONT_X1
    front = (px(fx1 - seam - ICON_NAVY_W), py(ICON_Y0), px(fx1), py(ICON_Y1))
    back = (px(fx1), py(ICON_Y0), px(fx1 + seam + ICON_CYAN_W), py(ICON_Y1))
    return front, back, seam * side * scale, ICON_TILE_RX * side * scale


def grow(rect, by):
    l, t, r, b = rect
    return (l - by, t - by, r + by, b + by)


def shrink(rect, by):
    return grow(rect, -by)


# ─────────────────────────────────────────────────────────────────────────────
# 字体：转曲
# ─────────────────────────────────────────────────────────────────────────────
#
# 规格允许「Inter / 思源黑体系」。本机没有 Inter，但有 Noto Sans SC——它就是
# 思源黑体（Source Han Sans）的 Google 发行名，与规格点名的体系同一个设计。
# 它是**可变字体**（wght 100–900），取字标用的 600 档。
#
# 轮廓烘焙进 `glyphs.json` 一并入库：重新生成资产时不需要再装字体，
# 交付出去的 SVG 更是完全不含字体引用。

FONT_CANDIDATES = (
    r"C:\Windows\Fonts\NotoSansSC-VF.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansSC-VF.ttf",
    "/System/Library/Fonts/NotoSansSC-VF.ttf",
)
FONT_FALLBACKS = (
    r"C:\Windows\Fonts\msyh.ttc",
    r"C:\Windows\Fonts\segoeui.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
)
HERE = os.path.dirname(os.path.abspath(__file__))
GLYPHS_JSON = os.path.join(HERE, "glyphs.json")

WM_CHARS = "nearDesk比邻Link"


def font_path() -> str:
    for p in FONT_CANDIDATES + FONT_FALLBACKS:
        if os.path.exists(p):
            return p
    raise FileNotFoundError("找不到可用字体：%r" % (FONT_CANDIDATES + FONT_FALLBACKS,))


def bake_glyphs(chars: str = WM_CHARS, weight: int = WM_WEIGHT) -> dict:
    """从字体抽出字形轮廓（转曲）。需要 fontTools，只在 ``--bake`` 时用。"""
    from fontTools.pens.boundsPen import BoundsPen
    from fontTools.pens.svgPathPen import SVGPathPen
    from fontTools.ttLib import TTFont
    from fontTools.varLib import instancer

    path = font_path()
    font = TTFont(path)
    if "fvar" in font:
        font = instancer.instantiateVariableFont(
            font, {"wght": weight}, inplace=False, updateFontNames=False
        )
    cmap = font.getBestCmap()
    glyphs = font.getGlyphSet()
    out = {}
    for ch in dict.fromkeys(chars):
        name = cmap.get(ord(ch))
        if name is None:
            raise KeyError("字体 %s 缺字形 %r" % (path, ch))
        glyph = glyphs[name]
        pen = SVGPathPen(glyphs, ntos=lambda v: ("%.1f" % v).rstrip("0").rstrip("."))
        glyph.draw(pen)
        bounds = BoundsPen(glyphs)
        glyph.draw(bounds)
        xmin, ymin, xmax, ymax = (int(round(v)) for v in (bounds.bounds or (0, 0, 0, 0)))
        out[ch] = {
            "d": pen.getCommands(),
            "adv": glyph.width,
            "xmin": xmin,
            "ymin": ymin,
            "xmax": xmax,
            "ymax": ymax,
        }
    return {
        "source": os.path.basename(path),
        "weight": weight,
        "upem": font["head"].unitsPerEm,
        "glyphs": out,
    }


def load_glyphs() -> dict:
    with open(GLYPHS_JSON, encoding="utf-8") as fh:
        return json.load(fh)


# ─────────────────────────────────────────────────────────────────────────────
# 文字：排版与光学居中
# ─────────────────────────────────────────────────────────────────────────────


def text_run(text: str, font_size: float, track: float, glyphs: dict) -> dict:
    """把一个词排成一段轮廓。

    返回的坐标仍是**字体单位**（y 向上、基线在 0）；调用方负责缩放与翻转到 SVG 坐标。

    ``items``  [(dx, glyph), ...]，dx 为该字形起点相对排版原点的偏移
    ``width``  整段宽度（含字距）
    ``y_top`` / ``y_bottom``  墨迹上下界（字体单位）
    """
    upem = glyphs["upem"]
    track_u = track / font_size * upem      # 字距（em 比例）→ 字体单位
    items, pen = [], 0.0
    for ch in text:
        g = glyphs["glyphs"][ch]
        items.append((pen, g))
        pen += g["adv"] + track_u
    return {
        "items": items,
        "width": pen - track_u,             # 末字后不加字距
        "y_top": max(g["ymax"] for _, g in items),
        "y_bottom": min(g["ymin"] for _, g in items),
    }


def baseline_optical(text, font_size, track, glyphs, tile_center_y) -> float:
    """把文字的**墨迹**光学居中到瓷砖中心，而不是按行盒居中。

    ``near`` 全是 x 高度字母、``Desk`` 带 D/k 的上伸部：两者若共用一条基线规则，
    总有一块砖里的词明显偏上或偏下。按各自墨迹的上下界取中才对齐。
    """
    run = text_run(text, font_size, track, glyphs)
    scale = font_size / glyphs["upem"]
    return tile_center_y + (run["y_top"] + run["y_bottom"]) / 2.0 * scale


# ─────────────────────────────────────────────────────────────────────────────
# SVG 出口
# ─────────────────────────────────────────────────────────────────────────────


def fmt(v) -> str:
    """SVG 数值：去掉尾随 0。"""
    s = ("%.4f" % float(v)).rstrip("0").rstrip(".")
    return s if s not in ("", "-") else "0"


SVG_HEAD = (
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" '
    'width="{w}" height="{h}" role="img" aria-label="{label}">\n'
    "  <title>{title}</title>\n"
)

BAN_LINE = (
    "无渐变 · 无阴影 · 无光晕 · 无透视 · 无 3D · 无底座支架 · 无显示器解剖细节；"
    "着色只有三色：海军蓝 %s · 青 %s · 白。" % (NAVY, CYAN)
)


def rect_svg(x, y, w, h, rx, fill=None, stroke=None, sw=0.0) -> str:
    s = '<rect x="%s" y="%s" width="%s" height="%s" rx="%s" fill="%s"' % (
        fmt(x), fmt(y), fmt(w), fmt(h), fmt(rx), fill or "none",
    )
    if stroke:
        s += ' stroke="%s" stroke-width="%s"' % (stroke, fmt(sw))
    return s + "/>"


def text_svg(text, font_size, track, glyphs, *, center_x, baseline_y, fill, indent="    ") -> str:
    """把一个词输出为 SVG ``<g>``：整体平移+缩放（含 y 翻转），逐字只做水平偏移。"""
    scale = font_size / glyphs["upem"]
    run = text_run(text, font_size, track, glyphs)
    x0 = center_x - run["width"] * scale / 2.0
    out = [
        '%s<g transform="translate(%s %s) scale(%s -%s)" fill="%s">'
        % (indent, fmt(x0), fmt(baseline_y), fmt(scale), fmt(scale), fill)
    ]
    for dx, g in run["items"]:
        out.append('%s  <path transform="translate(%s 0)" d="%s"/>' % (indent, fmt(dx), g["d"]))
    out.append("%s</g>" % indent)
    return "\n".join(out)


def svg_wordmark(theme: str = "light", *, texts=None, font_size=None, seam=None,
                 overlap=None) -> str:
    """主标（横版双瓷砖字标）。``theme``: light | dark。

    规格：**名字的排版就是产品的拓扑图**——左砖近端白字、右砖远端青字。

    青色位置：规格焊死的是「青色全局唯一强调位：右砖文字 / 缝隙 / caret **三选一**出现」。
    所以两砖**都填海军蓝**，青色只出现在 ``Desk`` 这个词上。
    （对照：`素材/品牌矢量/主标-横版双瓷砖.svg` 里右砖既填青、字又填青，
     于是青字落在青砖上——渲染出来 Desk 直接看不见。本模块以规格为准，不再重复那个错。）

    暗色反白版：两砖改勾线，描边转白，**青色保持不变**——它是产品状态色（"连接成功那一刻，
    远方亮了"），不因底色调整；两个主题下青色的位置也因此完全相同，都是 ``Desk`` 那个词。

    勾线版的层叠：空心砖**不能靠填充遮挡**，所以勾线版把后砖左缘对齐到缝线（前砖右缘）
    上——那一半后砖本来就该被前砖压住，不画出来即可，可见结果与亮底版逐点相同。
    这样勾线版可以做到**处处透明**（只有描边与文字），摆到任何深色底上都成立，
    不必往砖里填一个特定的底色（填了反而会在别的深色底上露出一块色斑）。
    """
    glyphs = load_glyphs()
    dark = theme == "dark"
    size = WM_SIZE if font_size is None else font_size
    seam = SEAM if seam is None else seam
    overlap = WM_OVERLAP if overlap is None else overlap

    front_text, back_text = texts or (WM_FRONT_TEXT, WM_BACK_TEXT)
    front_fill = None if dark else NAVY
    back_fill = None if dark else NAVY
    stroke = WHITE
    fx, fy = WM_FRONT
    bx, by = WM_BACK
    if dark:
        bx, overlap = fx + TILE_W, 0

    out = [
        SVG_HEAD.format(
            w=WM_W, h=WM_H, label=front_text + back_text,
            title="主标（横版双瓷砖）%s" % ("暗色反白版" if dark else "亮底版"),
        ),
        "  <!--\n",
        "    设计依据：需求/设计-品牌与命名.md §三（终版规格，焊死）。\n",
        "    两块纯圆角矩形瓷砖，几乎相触，中间一道缝——不是显示器，是两张推到一起的桌子。\n",
        "    缝 = %s，前砖压后砖 %s（层叠必须有压，缝由白描边承担，重叠不得超过缝宽）。\n"
        % (fmt(seam), fmt(overlap)),
        "    青色唯一强调位 = 右砖文字（两砖同色，故青字可读）。\n",
        "    文字已转曲（轮廓由 res/brand 生成器从 %s 抽出），无字体依赖。\n" % glyphs["source"],
        "    %s\n  -->\n" % BAN_LINE,
        '  <rect width="%d" height="%d" fill="%s"/>\n' % (WM_W, WM_H, DARKBG if dark else WHITE),
    ]

    bx, by = WM_BACK
    fx, fy = WM_FRONT
    if dark:
        bx = fx + TILE_W           # 勾线版：后砖左缘 = 缝线（理由见文档字符串）
    out.append("  <!-- 后砖（远端）：先绘制，因此位于前砖之下 -->\n")
    out.append("  " + rect_svg(bx, by, TILE_W, TILE_H, TILE_RX, back_fill, WHITE, seam) + "\n")
    out.append("  <!-- 前砖（近端）：后绘制，压住后砖左缘 %s 单位 -->\n" % fmt(overlap))
    out.append("  " + rect_svg(fx, fy, TILE_W, TILE_H, TILE_RX, front_fill, stroke, seam) + "\n")
    out.append("\n  <!-- 两词各居一砖：左 %s 白 · 右 %s 青（唯一的青） -->\n"
               % (front_text, back_text))

    for text, (tx, ty), fill in (
        (front_text, WM_FRONT, WHITE),
        (back_text, WM_BACK, CYAN),
    ):
        base = baseline_optical(text, size, WM_TRACK, glyphs, ty + TILE_H / 2.0)
        out.append(text_svg(
            text, size, WM_TRACK, glyphs,
            center_x=tx + TILE_W / 2.0, baseline_y=base, fill=fill,
        ) + "\n")
    return "".join(out) + "</svg>\n"


def svg_app_icon(*, comment=True, label="NearDesk", title=None) -> str:
    """App 图标（方形 1024，无字）——<48px 场景切换用的纯图形版。

    ``label`` / ``title`` 是给同族产品（nearLink）复用同一张图形时改署名用的：
    图形本身一个数值都不改。
    """
    out = [SVG_HEAD.format(w=ICON, h=ICON, label=label,
                           title=title or "App 图标（方形，无字）")]
    if comment:
        out += [
            "  <!--\n",
            "    方形适配：两块瓷砖改为**竖向面板**铺满方形，保持一前一后、触而不连的识别特征。\n",
            "    无字是刻意的：缩到 16px 仍可辨「两个方块中间一条缝」，本图标即该版本的方形形态。\n",
            "    几何归约成一句话：**前板右缘 = 后板左缘**，缝宽 = 白描边宽。\n",
            "    缝 %s、前板可见宽 %s、后板可见宽 %s、圆角 %s、卡片圆角 %s。\n"
            % (fmt(ICON_SEAM), fmt(ICON_NAVY_W), fmt(ICON_CYAN_W),
               fmt(ICON_TILE_RX), fmt(ICON_CARD_RX)),
            "    %s\n  -->\n" % BAN_LINE,
        ]
    out.append('  <rect width="%d" height="%d" rx="%s" fill="%s"/>\n'
               % (ICON, ICON, fmt(ICON_CARD_RX), WHITE))
    y0, y1 = ICON_Y0 * ICON, ICON_Y1 * ICON
    h = y1 - y0
    rx = ICON_TILE_RX * ICON
    fx1 = ICON_FRONT_X1 * ICON
    seam_px = ICON_SEAM * ICON
    out.append("  <!-- 后板（远端，青）：先绘制 -->\n")
    out.append("  " + rect_svg(fx1, y0, ICON_CYAN_W * ICON + seam_px, h, rx,
                               CYAN, WHITE, seam_px) + "\n")
    out.append("  <!-- 前板（近端，海军蓝）：后绘制，压住后板左缘 -->\n")
    out.append("  " + rect_svg(fx1 - seam_px - ICON_NAVY_W * ICON, y0,
                               ICON_NAVY_W * ICON + seam_px, h, rx,
                               NAVY, WHITE, seam_px) + "\n")
    return "".join(out) + "</svg>\n"


# ─────────────────────────────────────────────────────────────────────────────
# 光栅出口
# ─────────────────────────────────────────────────────────────────────────────


def supersample(size: int, budget: int = 4096, factor: int = 8) -> int:
    """按目标尺寸挑超采样倍数：小图多超采样，大图受 ``budget`` 限制。"""
    return max(1, min(factor, max(1, budget // max(1, size))))


def rounded(draw, rect, radius, fill=None, outline=None, width=0.0) -> None:
    """画圆角矩形。描边用「外框填色 + 内框回填」实现——PIL 自己的 ``outline``
    在圆角处有锯齿，而 SVG 的 stroke 是**居中**的，这里按同一语义画。"""
    l, t, r, b = rect
    if r < l:
        l, r = r, l
    if b < t:
        t, b = b, t
    if r - l <= 0 or b - t <= 0:
        return
    radius = max(0.0, min(radius, (r - l) / 2.0, (b - t) / 2.0))
    stroked = outline is not None and width > 0
    if stroked:
        outer = (l - width / 2.0, t - width / 2.0, r + width / 2.0, b + width / 2.0)
        _rr(draw, outer, radius + width / 2.0, fill=outline)
        inner = (l + width / 2.0, t + width / 2.0, r - width / 2.0, b - width / 2.0)
        inner_r = max(0.0, radius - width / 2.0)
    else:
        inner, inner_r = (l, t, r, b), radius
    if fill is not None:
        _rr(draw, inner, inner_r, fill=fill)
    elif stroked:
        _rr(draw, inner, inner_r, fill=CLEAR)      # 只描边：把内部挖成透明


def _rr(draw, rect, radius, fill):
    l, t, r, b = rect
    if r - l <= 0 or b - t <= 0:
        return
    radius = max(0.0, min(radius, (r - l) / 2.0, (b - t) / 2.0))
    draw.rounded_rectangle([l, t, r, b], radius=radius, fill=fill)


def render_app_icon(
    size: int,
    *,
    card: str | None = "rounded",     # rounded | circle | squircle | full | none
    inset: float = 0.0,               # 内容盒每边内缩（占画布比例）
    card_fill: str | None = WHITE,
    front_fill: str | None = NAVY,
    back_fill: str | None = CYAN,
    stroke: str | None = WHITE,
    hole: tuple | None = None,        # 两砖为描边空心时，内部回填什么色
    seam: float | None = None,
    tile_scale: float = 1.0,
    silhouette: str | None = None,    # 只画可见填充块的剪影（macOS 模板图 / 通知图标）
    card_scale: float = 1.0,
):
    """渲染 App 图标为 RGBA 图。"""
    from PIL import Image, ImageDraw

    ss = supersample(size)
    w = size * ss
    img = Image.new("RGBA", (w, w), CLEAR)
    draw = ImageDraw.Draw(img)

    cl, ct = (1.0 - card_scale) / 2.0 * w, (1.0 - card_scale) / 2.0 * w
    cr = w - cl
    if card == "full":
        draw.rectangle([0, 0, w - 1, w - 1], fill=rgba(card_fill or WHITE))
    elif card == "rounded":
        _rr(draw, (cl, ct, cr, cr), ICON_CARD_RX * (cr - cl), fill=rgba(card_fill or WHITE))
    elif card == "circle":
        draw.ellipse([cl, ct, cr, cr], fill=rgba(card_fill or WHITE))
    elif card == "squircle":
        _squircle(img, (cl, ct, cr, cr), rgba(card_fill or WHITE))

    inset_px = inset * w
    box = (inset_px, inset_px, w - inset_px, w - inset_px)
    s = seam if seam is not None else seam_for(size, ICON_SEAM)
    front, back, stroke_px, radius = icon_tiles(box, s, tile_scale)

    if silhouette:
        color = rgba(silhouette)
        for rect in (back, front):                       # 后画前板
            rounded(draw, shrink(rect, stroke_px / 2.0), radius, fill=color)
    else:
        stroke_rgba = rgba(stroke) if stroke else None
        for rect, fill in ((back, back_fill), (front, front_fill)):
            rounded(draw, rect, radius,
                    fill=rgba(fill) if fill else None,
                    outline=stroke_rgba, width=stroke_px)
            if not fill and hole is not None and (stroke_rgba is not None):
                rounded(draw, grow(rect, -stroke_px / 2.0), max(0.0, radius - stroke_px / 2.0),
                        fill=hole)

    return img.resize((size, size), Image.LANCZOS) if ss > 1 else img


def _squircle(img, rect, color) -> None:
    """Apple 的连续圆角（squircle）近似：超椭圆 |x|^n + |y|^n = 1，n=5。"""
    import numpy as np
    from PIL import Image

    l, t, r, b = (int(round(v)) for v in rect)
    w, h = r - l, b - t
    n = 5.0
    y, x = np.mgrid[0:h, 0:w]
    cx, cy = (w - 1) / 2.0, (h - 1) / 2.0
    a, bb = w / 2.0, h / 2.0
    d = (np.abs((x - cx) / a) ** n + np.abs((y - cy) / bb) ** n) ** (1.0 / n)
    alpha = np.clip((1.0 - d) * min(a, bb), 0.0, 1.0)
    layer = Image.new("RGBA", (w, h), color)
    layer.putalpha(Image.fromarray((alpha * 255).astype("uint8")))
    img.alpha_composite(layer, (l, t))


def render_wordmark_png(width: int, *, theme: str = "light", transparent: bool = True,
                        ss: int = 4, texts=None):
    """渲染横版字标为 RGBA 图（应用内 logo 用）。

    文字用与 SVG 同一份字体、同一份度量（``glyphs.json``），因此两边排版一致。
    ``texts`` 换词（同族产品复用），几何与字号一个字都不改。
    """
    from PIL import Image, ImageDraw, ImageFont

    glyphs = load_glyphs()
    dark = theme == "dark"
    scale = width / float(WM_W)
    height = int(round(WM_H * scale))
    W, H = width * ss, height * ss
    S = scale * ss

    img = Image.new("RGBA", (W, H), CLEAR)
    draw = ImageDraw.Draw(img)
    if not transparent:
        draw.rectangle([0, 0, W - 1, H - 1], fill=rgba(DARKBG if dark else WHITE))

    # 后砖先画，前砖压上去。暗色勾线版：两砖都只有描边、内部透明——此时后砖的左缘
    # 已挪到缝线上（bx = fx + TILE_W），那条本该死被压住的描边不再存在，也就不会
    # 从前砖透明的内部透出来。
    tiles = [(WM_FRONT[0] + TILE_W, WM_BACK[1]), WM_FRONT] if dark else [WM_BACK, WM_FRONT]
    for (tx, ty) in tiles:
        rect = (tx * S, ty * S, (tx + TILE_W) * S, (ty + TILE_H) * S)
        rounded(draw, rect, TILE_RX * S,
                fill=None if dark else rgba(NAVY),
                outline=rgba(WHITE), width=SEAM * S)

    font = ImageFont.truetype(font_path(), int(round(WM_SIZE * S)))
    if hasattr(font, "set_variation_by_axes"):
        try:
            font.set_variation_by_axes([WM_WEIGHT])
        except Exception:
            pass

    front_text, back_text = texts or (WM_FRONT_TEXT, WM_BACK_TEXT)
    for text, (tx, ty), fill in ((front_text, WM_FRONT, WHITE), (back_text, WM_BACK, CYAN)):
        glyphs_run = text_run(text, WM_SIZE, WM_TRACK, glyphs)
        base = baseline_optical(text, WM_SIZE, WM_TRACK, glyphs, ty + TILE_H / 2.0)
        # 推进量直接用 glyphs.json 的 adv（与 SVG 出口同一份），换算到画布单位；
        # PIL 没有字距，逐字自己推进，anchor="ls" = 左端 + 基线。
        per = WM_SIZE / glyphs["upem"]
        x = (tx + TILE_W / 2.0) - glyphs_run["width"] * per / 2.0
        for ch, (_, g) in zip(text, glyphs_run["items"]):
            draw.text((x * S, base * S), ch, font=font, fill=rgba(fill), anchor="ls")
            x += g["adv"] * per + WM_TRACK

    return img.resize((W // ss, H // ss), Image.LANCZOS)


# ─────────────────────────────────────────────────────────────────────────────
# 图标容器打包
#
# .ico 里每一档都由调用方**单独渲染**再交进来：Pillow 只会拿一张图缩放出所有档位，
# 那会让 16px 那档失去逐档调过的缝宽（缝又糊回一体）。
# ─────────────────────────────────────────────────────────────────────────────


def _dib(im) -> bytes:
    """32 位 BMP（DIB）项。小尺寸用它而不是 PNG 项——兼容性更老。"""
    w, h = im.size
    raw = im.tobytes("raw", "BGRA")
    rows = [raw[y * w * 4:(y + 1) * w * 4] for y in range(h)]
    xor = b"".join(reversed(rows))                  # BMP 自下而上
    stride = ((w + 31) // 32) * 4
    and_mask = b"\x00" * (stride * h)               # 32bpp 下透明由 alpha 表达
    header = struct.pack("<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0,
                         len(xor) + len(and_mask), 0, 0, 0, 0)
    return header + xor + and_mask


def write_ico(path: str, images) -> None:
    images = sorted(images, key=lambda im: im.width)
    entries, blobs, offset = b"", b"", 6 + 16 * len(images)
    for im in images:
        if im.width >= 256:
            buf = io.BytesIO()
            im.save(buf, "PNG")
            blob = buf.getvalue()
        else:
            blob = _dib(im)
        entries += struct.pack("<BBBBHHII", im.width % 256, im.height % 256,
                               0, 0, 1, 32, len(blob), offset)
        blobs += blob
        offset += len(blob)
    with open(path, "wb") as fh:
        fh.write(struct.pack("<HHH", 0, 1, len(images)) + entries + blobs)


ICNS_TYPES = {16: b"icp4", 32: b"icp5", 64: b"icp6", 128: b"ic07",
              256: b"ic08", 512: b"ic09", 1024: b"ic10"}


def write_icns(path: str, images) -> None:
    """把一组 RGBA 图写成 .icns（PNG 项，macOS 10.7+ 支持）。"""
    body = b""
    for im in sorted(images, key=lambda i: i.width):
        code = ICNS_TYPES.get(im.width)
        if not code:
            continue
        buf = io.BytesIO()
        im.save(buf, "PNG")
        blob = buf.getvalue()
        body += code + struct.pack(">I", len(blob) + 8) + blob
    with open(path, "wb") as fh:
        fh.write(b"icns" + struct.pack(">I", len(body) + 8) + body)
