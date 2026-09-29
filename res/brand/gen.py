#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""把品牌资产生成到各平台的落位处。

用法::

    python gen.py svg       # 只出矢量（交付/印刷/网页/Linux 图标/README）
    python gen.py icons     # 只出光栅（exe/窗口/任务栏/托盘/移动端）
    python gen.py all       # 两者都出（默认）
    python gen.py bake      # 重新从字体烘焙字形轮廓（需要 fontTools + 系统字体）
    python gen.py verify    # 校验落位产物 + 打印清单（不写文件）

产物清单与理由见同目录 README.md。本脚本不依赖 Inkscape/ImageMagick/浏览器。
"""

from __future__ import annotations

import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import nearbrand as nb
import nearlink_brand as nl

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))          # nearDesk/
DESIGN = os.path.abspath(os.path.join(REPO, "..", "素材", "品牌矢量"))

# 各平台每档单独渲染（而不是一张大图缩下去）：小尺寸那几档要用加宽的光学缝。
WINDOWS_ICO_SIZES = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)
MAC_ICNS_SIZES = (16, 32, 64, 128, 256, 512, 1024)

ANDROID_LAUNCHER = {"mdpi": 48, "hdpi": 72, "xhdpi": 96, "xxhdpi": 144, "xxxhdpi": 192}
ANDROID_FOREGROUND = {"mdpi": 108, "hdpi": 162, "xhdpi": 216, "xxhdpi": 324, "xxxhdpi": 432}
ANDROID_NOTIFY = {"mdpi": 24, "hdpi": 36, "xhdpi": 48, "xxhdpi": 72, "xxxhdpi": 96}

IOS_APPICON = {
    "Icon-App-20x20@1x.png": 20, "Icon-App-20x20@2x.png": 40, "Icon-App-20x20@3x.png": 60,
    "Icon-App-29x29@1x.png": 29, "Icon-App-29x29@2x.png": 58, "Icon-App-29x29@3x.png": 87,
    "Icon-App-40x40@1x.png": 40, "Icon-App-40x40@2x.png": 80, "Icon-App-40x40@3x.png": 120,
    "Icon-App-60x60@2x.png": 120, "Icon-App-60x60@3x.png": 180,
    "Icon-App-76x76@1x.png": 76, "Icon-App-76x76@2x.png": 152,
    "Icon-App-83.5x83.5@2x.png": 167, "Icon-App-1024x1024@1x.png": 1024,
}

# macOS 应用图标：内容盒占画布 824/1024（Apple 网格），外圈透明
MAC_INSET = 94 / 1024
# macOS 托盘：模板图，只有 alpha 有效；内容占 80%（与上游同规格）
MAC_TRAY_DARK = (60, 0.10)
MAC_TRAY_LIGHT = (48, 0.10)

WRITTEN: list[tuple[str, str]] = []      # (绝对路径, 说明)


def note(path: str, what: str) -> None:
    WRITTEN.append((path, what))


def save_png(path: str, im, what: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    im.save(path, "PNG", optimize=True)
    note(path, what)


def save_text(path: str, text: str, what: str) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(text)
    note(path, what)


def write_ico(path: str, sizes, what: str, **kw) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    nb.write_ico(path, [nb.render_app_icon(s, **kw) for s in sizes])
    note(path, what)


def write_icns(path: str, sizes, what: str, **kw) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    nb.write_icns(path, [nb.render_app_icon(s, **kw) for s in sizes])
    note(path, what)


# ─────────────────────────────────────────────────────────────────────────────
# 矢量
# ─────────────────────────────────────────────────────────────────────────────


def gen_svg() -> None:
    res = os.path.join(REPO, "res")
    flutter_assets = os.path.join(REPO, "flutter", "assets")

    app_icon = nb.svg_app_icon()
    wordmark_light = nb.svg_wordmark("light")
    wordmark_dark = nb.svg_wordmark("dark")

    save_text(os.path.join(res, "logo.svg"), app_icon,
              "应用图标矢量（上游此文件是 26×26 的 d 字形）")
    save_text(os.path.join(res, "scalable.svg"), app_icon,
              "Linux hicolor 可缩放图标（build.py / appimage 引用）")
    save_text(os.path.join(res, "logo-header.svg"), wordmark_light,
              "README 主标（29 个 README 共用这一个文件）")
    save_text(os.path.join(res, "logo-header-dark.svg"), wordmark_dark,
              "暗底主标（深色主题文档/网页可选，暂无引用）")
    save_text(os.path.join(res, "design.svg"), app_icon,
              "方形图标设计源（上游此文件是 600×600 的 d 字形）")
    save_text(os.path.join(res, "rustdesk-banner.svg"), wordmark_light,
              "横版 lockup（上游此文件是 d + rustdesk 组合；文件名待命名任务处理）")

    save_text(os.path.join(flutter_assets, "icon.svg"), app_icon,
              "应用内 loadIcon 的 SVG 回退（上游是蓝色 d 标）")

    # 设计侧（素材/品牌矢量）：同一批资产的入库副本，顺带把任务09 一直挂着的
    # 「文字未转曲」解决掉——这里出的主标已经全是 <path>，不含任何字体引用。
    if os.path.isdir(DESIGN):
        save_text(os.path.join(DESIGN, "主标-横版双瓷砖.svg"), wordmark_light,
                  "设计侧主标（已转曲）")
        save_text(os.path.join(DESIGN, "暗色模式反白版.svg"), wordmark_dark,
                  "设计侧暗底反白版（已转曲）")
        save_text(os.path.join(DESIGN, "App图标-方形.svg"), app_icon,
                  "设计侧方形图标")
        save_text(os.path.join(DESIGN, "主标-中文字标.svg"),
                  nb.svg_wordmark("light", texts=("比", "邻"), font_size=nb.WM_SIZE_CJK),
                  "设计侧中文主标（已转曲）")


def gen_nearlink_svg() -> None:
    assets = os.path.join(nl.NEARLINK_REPO, "assets")
    save_text(os.path.join(assets, "logo.svg"), nl.svg_logo("light"),
              "nearLink 主标（横版，参照 NearDesk 只换右砖的词）")
    save_text(os.path.join(assets, "logo-dark.svg"), nl.svg_logo("dark"),
              "nearLink 主标（暗底）")
    save_text(os.path.join(assets, "icon.svg"), nl.svg_icon(),
              "nearLink 方形图标（与 NearDesk 同族，仅署名不同）")


# ─────────────────────────────────────────────────────────────────────────────
# 光栅
# ─────────────────────────────────────────────────────────────────────────────


def gen_icons() -> None:
    res = os.path.join(REPO, "res")
    flutter = os.path.join(REPO, "flutter")
    assets = os.path.join(flutter, "assets")

    # ── Windows：exe 图标 / 窗口图标 / 任务栏图标 ──────────────────────────
    # 都走多尺寸 .ico，逐档单独渲染，让壳子挑最合适的那一档，而不是拿一张大图缩。
    write_ico(os.path.join(res, "icon.ico"), WINDOWS_ICO_SIZES,
              "exe 图标（资源管理器/任务栏/快捷方式）— build.rs winres 引用")
    write_ico(os.path.join(res, "tray-icon.ico"), WINDOWS_ICO_SIZES,
              "托盘图标兜底（PNG 资产不存在时用）— src/tray.rs include_bytes")
    write_ico(os.path.join(flutter, "windows", "runner", "resources", "app_icon.ico"),
              WINDOWS_ICO_SIZES,
              "窗口类兜底图标 — Runner.rc IDI_APP_ICON")
    write_ico(os.path.join(assets, "icon.ico"), WINDOWS_ICO_SIZES,
              "**运行时窗口图标**（标题栏+任务栏实际生效的那份）— win32_window.cpp")

    # ── 应用内资产（上游设计期望的五个文件，此前一个都不存在）────────────
    save_png(os.path.join(assets, "icon.png"), nb.render_app_icon(256),
             "托盘图标 + 应用内 loadIcon — src/tray.rs、flutter/common.dart")
    save_png(os.path.join(assets, "logo_light.png"),
             nb.render_wordmark_png(900, theme="light"),
             "应用内主标（浅色主题）— common.dart 按 Brightness 选")
    save_png(os.path.join(assets, "logo_dark.png"),
             nb.render_wordmark_png(900, theme="dark"),
             "应用内主标（深色主题）")
    save_png(os.path.join(assets, "logo.png"),
             nb.render_wordmark_png(900, theme="light"),
             "应用内主标（兜底）")

    # ── Linux 打包用的小尺寸 PNG ─────────────────────────────────────────
    # Cargo.toml 的 [package.metadata.bundle].icon、build.py 做 deb 时的
    # hicolor/256x256、各 rpm spec 与 PKGBUILD 都直接引用这四个文件。
    for name, size in (("32x32.png", 32), ("64x64.png", 64),
                       ("128x128.png", 128), ("128x128@2x.png", 256)):
        save_png(os.path.join(res, name), nb.render_app_icon(size),
                 f"Linux 图标 {size}px（Cargo bundle / deb / rpm / PKGBUILD 引用）")

    # ── 主图：给 flutter_launcher_icons 与打包脚本用的 1024 方形 ──────────
    save_png(os.path.join(res, "icon.png"), nb.render_app_icon(1024),
             "1024 方形主图（pubspec flutter_icons 的 image_path）")

    # ── macOS ─────────────────────────────────────────────────────────────
    save_png(os.path.join(res, "mac-icon.png"),
             nb.render_app_icon(1024, card="squircle", card_scale=1 - 2 * MAC_INSET),
             "macOS 应用图标源（超椭圆连续圆角，内容盒 824/1024）")
    write_icns(os.path.join(flutter, "macos", "Runner", "AppIcon.icns"), MAC_ICNS_SIZES,
               "macOS 应用图标 — Info.plist CFBundleIconFile",
               card="squircle", card_scale=1 - 2 * MAC_INSET)
    for name, (size, pad) in (("mac-tray-dark-x2.png", MAC_TRAY_DARK),
                              ("mac-tray-light-x2.png", MAC_TRAY_LIGHT)):
        save_png(os.path.join(res, name),
                 nb.render_app_icon(size, card=None, silhouette=nb.WHITE,
                                    inset=pad, tile_scale=1 - 2 * pad),
                 "macOS 托盘模板图（只用 alpha；两砖剪影，缝透明）")

    # ── Android ───────────────────────────────────────────────────────────
    android = os.path.join(flutter, "android", "app", "src", "main", "res")
    for dens, size in ANDROID_LAUNCHER.items():
        save_png(os.path.join(android, f"mipmap-{dens}", "ic_launcher.png"),
                 nb.render_app_icon(size, card="rounded", card_scale=0.82),
                 f"Android 传统启动图标 {dens}（{size}px）")
        save_png(os.path.join(android, f"mipmap-{dens}", "ic_launcher_round.png"),
                 nb.render_app_icon(size, card="circle", card_scale=0.93, tile_scale=0.86),
                 f"Android 圆形启动图标 {dens}（{size}px）")
        save_png(os.path.join(android, f"mipmap-{dens}", "ic_launcher_foreground.png"),
                 nb.render_app_icon(ANDROID_FOREGROUND[dens], card=None, tile_scale=0.70),
                 f"Android 自适应图标前景层 {dens}（无卡片，白底由 @color/ic_launcher_background 给）")
        save_png(os.path.join(android, f"mipmap-{dens}", "ic_stat_logo.png"),
                 nb.render_app_icon(ANDROID_NOTIFY[dens], card=None,
                                    silhouette=nb.WHITE, inset=0.04, tile_scale=1 - 0.08),
                 f"Android 通知栏图标 {dens}（白剪影，系统自己染色）")

    # ── iOS：满幅不透明，系统自己切圆角，禁 alpha ─────────────────────────
    ios = os.path.join(flutter, "ios", "Runner", "Assets.xcassets", "AppIcon.appiconset")
    for name, size in IOS_APPICON.items():
        save_png(os.path.join(ios, name), nb.render_app_icon(size, card="full"),
                 f"iOS 应用图标 {size}px")

    # ── nearLink ──────────────────────────────────────────────────────────
    nl_assets = os.path.join(nl.NEARLINK_REPO, "assets")
    for size in (256, 512, 1024):
        save_png(os.path.join(nl_assets, f"icon-{size}.png"), nl.render_icon(size),
                 f"nearLink 方形图标 {size}px")


def sync_embedded_icon() -> None:
    """替换 `src/ui.rs::get_icon()` 里内嵌的 base64 图标。

    那是个**无条件编译**的 ``pub fn``：Flutter 构建下没人调用它（只有 sciter 线的
    ``.tis`` 会用 ``view.windowIcon``），但二进制里照样带着一段 5KB 的上游蓝色图标。
    这里把它换成我们的图标，尺寸与内容占比都按原 blob 保持一致（macOS 那份是
    有留白的 128，另一份满幅），所以调用方的行为一点不变。
    """
    import base64
    import io
    import re

    import numpy as np
    from PIL import Image

    path = os.path.join(REPO, "src", "ui.rs")
    src = open(path, encoding="utf-8").read()
    pattern = re.compile(r'"data:image/png;base64,([A-Za-z0-9+/=]+)"')

    # 内容占比固定写死（不反推测得的占比）：反推会让每次生成都比上一次大一点点。
    MAC_PAD_COVERAGE = 104 / 128      # 上游那份 macOS 图就是 128 画布留 12 边距

    def repl(match):
        raw = base64.b64decode(match.group(1))
        im = Image.open(io.BytesIO(raw)).convert("RGBA")
        alpha = np.array(im)[..., 3]
        ys, xs = np.nonzero(alpha > 8)
        coverage = (xs.max() - xs.min() + 1) / im.width if len(xs) else 1.0
        # 有留白的那份是 macOS（见源码注释「128x128 on 160x160 canvas」那一路）
        if coverage < 0.95:
            new = nb.render_app_icon(im.width, card="squircle", card_scale=MAC_PAD_COVERAGE)
            tag = "macOS 版（超椭圆 + 留白）"
        else:
            new = nb.render_app_icon(im.width, card="rounded")
            tag = "满幅版"
        buf = io.BytesIO()
        new.save(buf, "PNG", optimize=True)
        print("  src/ui.rs 内嵌图标 %s  %s → %s"
              % (im.size, tag, "%d 字节" % len(buf.getvalue())))
        return '"data:image/png;base64,%s"' % base64.b64encode(buf.getvalue()).decode("ascii")

    new_src, n = pattern.subn(repl, src)
    if n == 0:
        raise RuntimeError("src/ui.rs 里没找到内嵌图标，源头变了，请重新确认")
    if new_src != src:
        open(path, "w", encoding="utf-8", newline="\n").write(new_src)
        note(path, "内嵌 base64 图标（原为上游 RustDesk 标志）")


# ─────────────────────────────────────────────────────────────────────────────
# 校验与清单
# ─────────────────────────────────────────────────────────────────────────────


def verify() -> int:
    """校验落位产物：存在、尺寸对、色板只在品牌三色内、禁令节点不存在。"""
    import re

    problems = []
    print("=== 矢量产物的结构校验 ===")
    for path, what in WRITTEN:
        if not path.endswith(".svg"):
            continue
        text = open(path, encoding="utf-8").read()
        banned = [n for n in ("linearGradient", "radialGradient", "filter",
                              "feGaussian", "<image", "<text") if n in text]
        if banned:
            problems.append("%s 含禁用节点/字体引用: %s" % (path, banned))
        colors = {c.upper() for c in re.findall(r"#[0-9A-Fa-f]{6}", text)}
        extra = colors - {nb.NAVY, nb.CYAN, nb.WHITE, nb.DARKBG}
        if extra:
            problems.append("%s 出现三色之外的颜色: %s" % (path, sorted(extra)))
        # 渲染一遍：出不来就说明结构有问题（也能把禁令守住）
        try:
            import svgcheck
            svgcheck.render(text, size=128, supersample=2)
        except Exception as exc:                                  # noqa: BLE001
            problems.append("%s 渲染失败: %s" % (path, exc))
        print("  OK  %-58s %s" % (os.path.relpath(path, REPO), what))

    print("\n=== 光栅产物的尺寸校验 ===")
    from PIL import Image

    expect = {}
    for dens, size in ANDROID_LAUNCHER.items():
        expect[os.path.join(REPO, "flutter", "android", "app", "src", "main", "res",
                            f"mipmap-{dens}", "ic_launcher.png")] = (size, size)
    for path, (w, h) in expect.items():
        with Image.open(path) as im:
            if im.size != (w, h):
                problems.append("%s 尺寸 %s ≠ 期望 %s" % (path, im.size, (w, h)))

    # 关键路径的存在性（构建/打包会直接引用）
    must = [
        "res/icon.ico", "res/tray-icon.ico", "res/icon.png", "res/mac-icon.png",
        "res/mac-tray-dark-x2.png", "res/mac-tray-light-x2.png",
        "res/scalable.svg", "res/logo.svg", "res/logo-header.svg",
        "flutter/windows/runner/resources/app_icon.ico",
        "flutter/assets/icon.ico", "flutter/assets/icon.png", "flutter/assets/icon.svg",
        "flutter/assets/logo.png", "flutter/assets/logo_light.png",
        "flutter/assets/logo_dark.png",
        "flutter/macos/Runner/AppIcon.icns",
        "flutter/ios/Runner/Assets.xcassets/AppIcon.appiconset/Icon-App-1024x1024@1x.png",
    ]
    print("\n=== 关键落位点 ===")
    for rel in must:
        p = os.path.join(REPO, rel)
        ok = os.path.exists(p)
        print("  %s  %s" % ("OK " if ok else "缺失", rel))
        if not ok:
            problems.append("缺少 %s" % rel)

    print()
    if problems:
        print("!! 校验未通过：")
        for p in problems:
            print("   -", p)
        return 1
    print("全部通过。")
    return 0


def main(argv) -> int:
    cmd = argv[1] if len(argv) > 1 else "all"
    if cmd == "bake":
        data = nb.bake_glyphs()
        with open(nb.GLYPHS_JSON, "w", encoding="utf-8") as fh:
            json.dump(data, fh, ensure_ascii=False, separators=(",", ":"))
        print("已从 %s 烘焙 %d 个字形 → %s"
              % (data["source"], len(data["glyphs"]), nb.GLYPHS_JSON))
        return 0
    if cmd == "verify":
        return verify()

    if cmd in ("all", "svg"):
        gen_svg()
        gen_nearlink_svg()
    if cmd in ("all", "icons"):
        gen_icons()
        sync_embedded_icon()

    for path, what in WRITTEN:
        print("  %-64s %s" % (os.path.relpath(path, os.path.dirname(REPO)), what))
    print("\n共写出 %d 个文件。" % len(WRITTEN))
    if cmd == "all":
        print()
        return verify()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
