#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""最小 SVG 光栅器 —— **只用来核验本目录自己产出的 SVG**，不是通用渲染器。

为什么要有它：本机没有 Inkscape / ImageMagick，Chrome 与 Edge 的 ``--headless
--screenshot`` 也不出文件（试过，见 `素材/品牌矢量/README.md`），于是「渲染出来用眼睛
看一遍」这一步一直做不了——任务09 因此把视觉验收列为未完成项。

它只认 ``<rect>`` / ``<path>`` / ``<g transform>``（外加 ``<title>`` 之类的元信息），
**遇到不认识的东西直接报错**，所以它同时也是"产出物没跑偏"的守卫：哪天有人往资产生成器里
加了渐变、滤镜或位图，这里会先炸。
"""

from __future__ import annotations

import re
import xml.etree.ElementTree as ET

SVG_NS = "http://www.w3.org/2000/svg"

# 路径命令 → 坐标对数（用于切分数字流）；Z 不吃参数
_ARITY = {"M": 2, "L": 2, "H": 1, "V": 1, "Q": 4, "C": 6, "Z": 0}
_NUM = re.compile(r"[MmLlHhVvQqCcZz]|-?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?")


class UnsupportedSVG(Exception):
    pass


# ── 仿射变换：只支持 平移 + 缩放（本目录的产出只用这两种） ──────────────────
#
# 表示成 x' = ax * x + tx, y' = ay * y + ty


class Xf:
    def __init__(self, ax=1.0, ay=1.0, tx=0.0, ty=0.0):
        self.ax, self.ay, self.tx, self.ty = ax, ay, tx, ty

    def then(self, inner: "Xf") -> "Xf":
        """先应用 ``inner``，再应用自身。"""
        return Xf(
            self.ax * inner.ax,
            self.ay * inner.ay,
            self.ax * inner.tx + self.tx,
            self.ay * inner.ty + self.ty,
        )

    def point(self, x, y):
        return (self.ax * x + self.tx, self.ay * y + self.ty)

    def scalar(self, v, axis="x"):
        return abs(self.ax if axis == "x" else self.ay) * v


_TRANSFORM = re.compile(r"(translate|scale|matrix)\s*\(([^)]*)\)")


def parse_transform(text: str) -> Xf:
    xf = Xf()
    for name, args in _TRANSFORM.findall(text or ""):
        vals = [float(v) for v in re.split(r"[\s,]+", args.strip()) if v]
        if name == "translate":
            step = Xf(1.0, 1.0, vals[0], vals[1] if len(vals) > 1 else 0.0)
        elif name == "scale":
            step = Xf(vals[0], vals[1] if len(vals) > 1 else vals[0], 0.0, 0.0)
        else:
            if len(vals) != 6 or vals[1] or vals[2]:
                raise UnsupportedSVG("只支持平移+缩放的 matrix：%r" % args)
            step = Xf(vals[0], vals[3], vals[4], vals[5])
        xf = xf.then(step)          # 后写的先作用
    return xf


# ── 路径解析（M/L/H/V/Q/C/Z，绝对与相对都吃） ──────────────────────────────


def parse_path(d: str):
    """返回若干条折线（每条是一个闭合/开放轮廓的点列，坐标仍为局部坐标）。"""
    tokens = _NUM.findall(d)
    i, cmd = 0, None
    x = y = sx = sy = 0.0
    contours, current = [], None

    def flush():
        nonlocal current
        if current and len(current) >= 3:
            contours.append(current)
        current = None

    while i < len(tokens):
        tok = tokens[i]
        if re.match(r"[A-Za-z]", tok):
            cmd = tok
            i += 1
            if cmd in "Zz":
                flush()
                x, y = sx, sy
                continue
        elif cmd is None:
            raise UnsupportedSVG("路径以数字开头：%r" % d[:40])
        elif cmd in "Mm":
            cmd = "L" if cmd == "M" else "l"      # M 之后的隐式坐标对当作 L

        rel = cmd.islower()
        c = cmd.upper()
        n = _ARITY[c]
        args = [float(v) for v in tokens[i:i + n]]
        i += n

        if c == "M":
            flush()
            x, y = (x + args[0], y + args[1]) if rel else (args[0], args[1])
            sx, sy = x, y
            current = [(x, y)]
        elif c == "L":
            x, y = (x + args[0], y + args[1]) if rel else (args[0], args[1])
            current = (current or [(x, y)]) + [(x, y)]
        elif c == "H":
            x = x + args[0] if rel else args[0]
            current = (current or [(x, y)]) + [(x, y)]
        elif c == "V":
            y = y + args[0] if rel else args[0]
            current = (current or [(x, y)]) + [(x, y)]
        elif c == "Q":
            x1, y1, x2, y2 = args
            if rel:
                x1, y1, x2, y2 = x + x1, y + y1, x + x2, y + y2
            current = (current or [(x, y)]) + _quad(x, y, x1, y1, x2, y2)
            x, y = x2, y2
        elif c == "C":
            x1, y1, x2, y2, x3, y3 = args
            if rel:
                x1, y1, x2, y2, x3, y3 = (x + x1, y + y1, x + x2, y + y2, x + x3, y + y3)
            current = (current or [(x, y)]) + _cubic(x, y, x1, y1, x2, y2, x3, y3)
            x, y = x3, y3
    flush()
    return contours


def _quad(x0, y0, x1, y1, x2, y2, steps=24):
    out = []
    for k in range(1, steps + 1):
        t = k / steps
        u = 1 - t
        out.append((u * u * x0 + 2 * u * t * x1 + t * t * x2,
                    u * u * y0 + 2 * u * t * y1 + t * t * y2))
    return out


def _cubic(x0, y0, x1, y1, x2, y2, x3, y3, steps=24):
    out = []
    for k in range(1, steps + 1):
        t = k / steps
        u = 1 - t
        out.append((u**3 * x0 + 3 * u * u * t * x1 + 3 * u * t * t * x2 + t**3 * x3,
                    u**3 * y0 + 3 * u * u * t * y1 + 3 * u * t * t * y2 + t**3 * y3))
    return out


# ── 光栅化 ────────────────────────────────────────────────────────────────


def render(svg_text: str, size=None, supersample=4):
    """把 SVG 渲染成 RGBA 图。``size`` 为目标宽度（等比）；None = viewBox 尺寸。"""
    from PIL import Image, ImageChops, ImageDraw

    root = ET.fromstring(svg_text)
    vb = [float(v) for v in root.get("viewBox").split()]
    vw, vh = vb[2], vb[3]
    scale = (size / vw) if size else 1.0
    ss = supersample
    # 先定最终像素尺寸、再乘超采样倍数——与 `nearbrand` 的取整方式对齐，
    # 否则两条出口会差一像素，逐像素比对就没法做了。
    out_w, out_h = int(round(vw * scale)), int(round(vh * scale))
    W, H = out_w * ss, out_h * ss

    base = Xf(scale * ss, scale * ss, -vb[0] * scale * ss, -vb[1] * scale * ss)
    img = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    _walk(root, base, img, {"fill": "black"})   # SVG 默认填充是黑

    if ss > 1:
        img = img.resize((out_w, out_h), Image.LANCZOS)
    return img


def _walk(node, xf, img, inherited):
    for child in node:
        tag = child.tag.replace("{%s}" % SVG_NS, "")
        if tag in ("title", "desc", "metadata"):
            continue
        inner = xf
        if child.get("transform"):
            inner = xf.then(parse_transform(child.get("transform")))
        # fill / stroke / stroke-width 在 SVG 里是可继承属性
        style = dict(inherited)
        for key in ("fill", "stroke", "stroke-width"):
            if child.get(key) is not None:
                style[key] = child.get(key)
        if tag == "g":
            _walk(child, inner, img, style)
        elif tag == "rect":
            _rect(child, inner, img, style)
        elif tag == "path":
            _path(child, inner, img, style)
        else:
            raise UnsupportedSVG("产出物里出现了不该有的 <%s>（禁令：无渐变/滤镜/位图）" % tag)


def _paint(style, key, default=None):
    v = style.get(key, default)
    if v in (None, "none"):
        return None
    if not v.startswith("#"):
        raise UnsupportedSVG("只允许纯色填充，收到 %s=%r（禁令：无渐变）" % (key, v))
    h = v.lstrip("#")
    if len(h) == 3:
        h = "".join(c * 2 for c in h)
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4)) + (255,)


def _num(node, key, default=0.0):
    v = node.get(key)
    return float(v) if v is not None else default


def _rect(node, xf, img, style):
    from PIL import Image, ImageDraw

    x, y = _num(node, "x"), _num(node, "y")
    w, h = _num(node, "width"), _num(node, "height")
    rx = _num(node, "rx")
    fill, stroke = _paint(style, "fill"), _paint(style, "stroke")
    sw = float(style.get("stroke-width") or 0)
    if w <= 0 or h <= 0:
        return

    x0, y0 = xf.point(x, y)
    x1, y1 = xf.point(x + w, y + h)
    rx_px = xf.scalar(rx)
    sw_px = xf.scalar(sw)
    layer = Image.new("RGBA", img.size, (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    box = (min(x0, x1), min(y0, y1), max(x0, x1), max(y0, y1))
    if stroke is not None and sw_px > 0:
        _rr(d, _grow(box, sw_px / 2), rx_px + sw_px / 2, stroke)
        inner, inner_r = _grow(box, -sw_px / 2), max(0.0, rx_px - sw_px / 2)
    else:
        inner, inner_r = box, rx_px
    # fill=none 的描边形状：外框填完描边色后必须把内部**挖空**，否则会画成实心块
    _rr(d, inner, inner_r, fill if fill is not None else (0, 0, 0, 0))
    img.alpha_composite(layer)


def _grow(box, by):
    return (box[0] - by, box[1] - by, box[2] + by, box[3] + by)


def _rr(draw, box, radius, color):
    l, t, r, b = box
    if r - l <= 0 or b - t <= 0:
        return
    radius = max(0.0, min(radius, (r - l) / 2, (b - t) / 2))
    if radius <= 0.5:
        draw.rectangle([l, t, r, b], fill=color)
    else:
        draw.rounded_rectangle([l, t, r, b], radius=radius, fill=color)


def _path(node, xf, img, style):
    """路径按**奇偶填充**（even-odd）逐轮廓异或——字形轮廓的嵌套只有一层，
    奇偶与非零在这一类图形上等价。"""
    from PIL import Image, ImageChops, ImageDraw

    color = _paint(style, "fill")
    d_attr = node.get("d")
    if not d_attr:
        raise UnsupportedSVG("<path> 没有 d")
    if color is None:
        return
    mask = Image.new("L", img.size, 0)
    for contour in parse_path(d_attr):
        pts = [xf.point(px, py) for px, py in contour]
        layer = Image.new("L", img.size, 0)
        ImageDraw.Draw(layer).polygon(pts, fill=255)
        mask = ImageChops.difference(mask, layer)
    if _paint(style, "stroke") is not None:
        raise UnsupportedSVG("路径描边未支持：%r" % style.get("stroke"))
    tint = Image.new("RGBA", img.size, color)
    tint.putalpha(mask)
    img.alpha_composite(tint)
