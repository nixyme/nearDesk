# 品牌资产生成器（nearDesk / nearLink）

> 上位规范：[`需求/设计-品牌与命名.md`](../../../需求/设计-品牌与命名.md) §三「终版品牌规格（焊死）」。
> 设计侧素材与概念稿：[`素材/品牌矢量/`](../../../素材/品牌矢量/)。

这个目录是**已落位品牌资产的单一真源**。几何、配色、字形轮廓都在 `nearbrand.py` 里以常量
给出，SVG 与光栅两个出口共用同一套数值；任何平台上的图标都由这里生成，不允许在别处另写一份。

## 为什么要有它

任务09 产出了 8 个矢量化资产，但卡在两件事上：

1. **文字没转曲**（全部 SVG 仍以 `<text>` 引用 Inter/思源黑体）——交付方没装字体排版就会静默变，
   印刷厂也只要曲线文件；
2. **渲染观感从没人眼确认过**——本机没有 Inkscape/ImageMagick，Chrome 与 Edge 的
   `--headless --screenshot` 也不出文件，于是"导出 PNG 目视核对"这一步一直做不了。

本目录把这两件事都解决掉：字形用 fontTools 从系统字体抽出轮廓**转曲**（`glyphs.json` 入库，
生成时不再需要字体）；同时带一个小型 SVG 光栅器（`svgcheck.py`，只认自己产出的那几种元素），
于是"把 SVG 渲染出来看一眼"在本机就能做，并且**能比对 SVG 与光栅两条出口是否逐点一致**。

## 重新生成

```bash
python res/brand/gen.py all       # 出全部落位产物（矢量 + 光栅）并自校验
python res/brand/gen.py svg       # 只出矢量
python res/brand/gen.py icons     # 只出光栅
python res/brand/gen.py verify    # 只校验，不写文件
python res/brand/gen.py bake      # 从系统字体重新烘焙字形轮廓（需要 fontTools）
python res/brand/check.py         # SVG 出口 vs 光栅出口，逐像素比对
python res/brand/preview.py       # 出给人看的评审图（任务栏/托盘/商店位实景底色）
```

依赖：Python 3.10+、Pillow、numpy；重新烘焙字形还需要 fontTools 与一款可商用几何无衬线
（本机用 `C:\Windows\Fonts\NotoSansSC-VF.ttf`，即**思源黑体**的 Google 发行名，规格点名的就是这一系；
取 wght 600 档）。生成资产本身**不需要** Inkscape、ImageMagick 或浏览器。

## 落位表（谁在读这些文件）

| 产物 | 用途 | 谁引用 |
|---|---|---|
| `res/icon.ico` | exe 图标（资源管理器 / 任务栏 / 快捷方式） | `build.rs` → winres |
| `res/tray-icon.ico` | 托盘图标兜底 | `src/tray.rs` `include_bytes!` |
| `flutter/assets/icon.ico` | **运行时窗口图标**（标题栏 + 任务栏实际生效的那份） | `flutter/windows/runner/win32_window.cpp` |
| `flutter/windows/runner/resources/app_icon.ico` | 窗口类兜底图标 | `Runner.rc` `IDI_APP_ICON` |
| `flutter/assets/icon.png` | 托盘图标 + 应用内 `loadIcon()` | `src/tray.rs`、`flutter/lib/common.dart` |
| `flutter/assets/logo_light.png` / `logo_dark.png` / `logo.png` | 应用内主标（按主题选，均 ≤300×60） | `flutter/lib/common.dart` `loadLogo()` |
| `flutter/assets/icon.svg` | `loadIcon()` 的 SVG 回退 | `flutter/lib/common.dart` |
| `res/logo-header.svg` | README 主标（29 个 README 共用） | `README.md`、`docs/README-*.md` |
| `res/logo-header-dark.svg` | 暗底主标（暂无引用，备用） | — |
| `res/scalable.svg` | Linux hicolor 可缩放图标 | `build.py`、`appimage/*.yml` |
| `res/logo.svg`、`res/design.svg`、`res/rustdesk-banner.svg` | 图标/字标矢量（后两者的**文件名**待命名任务处理） | 无引用 |
| `res/32x32.png` `64x64.png` `128x128.png` `128x128@2x.png` | Linux 打包图标 | `Cargo.toml` bundle、`build.py`、各 rpm spec、`PKGBUILD` |
| `res/icon.png` | 1024 方形主图 | `flutter/pubspec.yaml` `flutter_icons.image_path` |
| `res/mac-icon.png` | macOS 图标源（超椭圆，内容盒 824/1024） | `flutter/pubspec.yaml` |
| `res/mac-tray-dark-x2.png` / `mac-tray-light-x2.png` | macOS 托盘模板图（只用 alpha） | `src/tray.rs` |
| `flutter/macos/Runner/AppIcon.icns` | macOS 应用图标 | `Info.plist` `CFBundleIconFile` |
| `flutter/android/.../mipmap-*/ic_launcher.png` | Android 传统图标 | `AndroidManifest.xml` |
| `flutter/android/.../mipmap-*/ic_launcher_round.png` | Android 圆形图标 | `AndroidManifest.xml` `roundIcon` |
| `flutter/android/.../mipmap-*/ic_launcher_foreground.png` | Android 自适应图标前景层 | `mipmap-anydpi-v26/ic_launcher.xml` |
| `flutter/android/.../mipmap-*/ic_stat_logo.png` | Android 通知栏图标（白剪影） | `android/app/src/main/kotlin/...` |
| `flutter/ios/.../AppIcon.appiconset/*.png` | iOS 应用图标（满幅、不透明） | Xcode 资源目录 |
| `nearLink/assets/*` | nearLink 主标 / 暗底主标 / 方形图标 | `nearLink/README.md` |
| `src/ui.rs` 内嵌 base64 图标 | sciter 线 `view.windowIcon`（Flutter 构建下不调用，但会被编进二进制） | `src/ui/get_icon()` |

## 锁死的量（改这些值之前先读规格）

| 项 | 值 |
|---|---|
| 三色 | 海军蓝 `#1B2A4A` · 青 `#00C2D1` · 白 `#FFFFFF`；暗色底 `#0F1A2E`（仅暗色模式背景） |
| 青色落点 | 每个资产里**只能出现一次**：右砖文字 / 缝隙 / caret 三选一 |
| 主标画布 | 1300×400；砖 540×230，圆角 32；缝 14；前砖压后砖 10；后砖上移 56；字号 130 / 字距 −3 |
| App 图标 | 1024×1024；卡片圆角 224；**前板右缘 = 后板左缘**；缝 26；前板可见宽 418、后板可见宽 202 |
| 禁令 | 无渐变 / 阴影 / 光晕 / 透视 / 3D / 底座支架 / 显示器解剖细节 |
| 字体 | 几何无衬线（Inter / 思源黑体系），**必须转曲** |

### 文字的光学居中

`near` 全是 x 高度字母、`Desk` / `Link` 带上伸部（`k` 比 `D` 还高一档）。两块砖里的词若共用同一套
基线规则，总有一块明显偏上或偏下。生成器按**各自墨迹的上下界**取中（`baseline_optical()`），
所以两词的墨迹中心都精确落在各自砖心上——`check.py` 之外的落位校验会打印这两个数。

### 小尺寸的光学缝

规格缝在 16px 下只有 0.41px，缩略时整条缝糊成一体，"两个方块中间一条缝"这个**核心识别特征**
就没了。生成器对每个像素尺寸单独渲染，并在缝不足 `MIN_SEAM_PX = 0.9` 像素时按比例加宽——
**只加宽缝，两块瓷砖的可见尺寸不变**（不是把图形放大）。实用上 16–32px 会用到加宽值，
≥36px 就是规格原值。这条修正只影响"缩略后还认不认得出"，不改变任何尺寸下的图形比例。

## 生成过程中查出并修掉的两处资产缺陷

任务09 的资产此前从未渲染过，两个缺陷都只有在渲染时才看得见：

1. **青色在同一资产里用了两次，导致青字落在青砖上。**
   `素材/品牌矢量/主标-横版双瓷砖.svg` 里右砖既 `fill="#00C2D1"`、`Desk` 字又填同色 ⇒
   渲染出来 **`Desk` 完全看不见**（暗色反白版同理：青描边 + 青字）。
   规格焊死的是「青色全局唯一强调位：右砖文字 / 缝隙 / caret **三选一**出现」，
   本目录按规格实现为**两砖同为海军蓝、青色只出现在 `Desk` 这个词上**，两个主题下青色位置一致。

2. **勾线版（暗色反白）里"前砖压后砖"的遮挡不成立。**
   空心砖不能靠填充遮挡，后砖那条本该被压住的左描边会从前砖透明的内部透出来，在砖中间留下
   一道竖向细线。修法：勾线版把后砖左缘对齐到缝线上——那一半本来就不该被画出来，可见结果与
   亮底版逐点相同。这样勾线版可以做到处处透明，摆到任何深色底上都成立，不必往砖里填一个特定底色。

## 验证

每次 `gen.py all` 结束会自动跑三项：

- **矢量结构**：无 `linearGradient`/`radialGradient`/`filter`/`feGaussian`/`<image>`（禁令），
  **无 `<text>`**（转曲了），配色只落在三色 + 暗色底内，且每个文件都能被 `svgcheck` 渲染出来；
- **光栅尺寸**：Android 各密度档与目录名标称的像素数一致；
- **关键落位点**：上面那张表里构建/打包会直接引用的文件必须存在。

另外两个可以手工跑的硬验证：

```bash
python res/brand/check.py     # SVG 出口 vs 光栅出口逐像素比对，明显差异应 <0.5%（实测 0.22–0.37%，全在边缘抗锯齿）
```

`.ico` / `.icns` 容器本身也是实测过的：用 Windows 的 `user32!LoadImageW` 逐档加载（16/24/32/48/256
全部返回正确尺寸），`.icns` 容器按 `icns` 格式逐项解析（icp4…ic10 七项全部可解码、声明长度与实际一致）。

## 交给设计师的两件事（不影响本轮落位）

1. **App 图标的板宽比例**：现版是一块宽前板（可见 418/1024）压一块窄后板（可见 202/1024），
   两板同高、无纵向错位。任务09 把该文件标为"设计师手工活"，并规定**缝宽、遮挡关系、三色分配
   三项不得改动**，但允许微调间距与圆角。若要更明确的"一前一后"，可考虑给后板加纵向错位
   （像主标那样上移 56）——那会改变遮挡关系，需要重走规格，故本轮**没有动**。
2. **小尺寸三档与五人画图测试**：`preview.py` 已经能把 16/24/32/48/256px 摆在浅/深两种任务栏底色上，
   小尺寸这档的目视核对可以照着它做；五人画图测试仍由用户执行。

## nearLink

`nearLink/assets/` 的三个文件由 `nearlink_brand.py` 生成。用户定调（2026-09-21 原话）：
**「参照NearDesk设计NearLink不就好了」**——所以这里**不新设任何东西**：

- 主标 = `nb.svg_wordmark(theme, texts=("near", "Link"))`，与 NearDesk 主标**逐值相同**
  （画布、砖、缝 14、压 10、上移 56、字号 130 / 字距 −3 全部复用）；
- 方形图标 = `nb.svg_app_icon(label="nearLink")`，图形与 NearDesk 的 App 图标**逐值相同**；
- 青色落点照旧在规格三选一的「右砖文字」上（NearDesk 是 `Desk` 青、nearLink 是 `Link` 青）。

`nearlink_brand.py` 因此只是 `nearbrand` 的一层薄封装，**不含任何自己的几何常量**。
两个产品的标志差一个词、同一个家族的视觉。

> 早期一版曾给 nearLink 另设"加宽缝 + 缝里一条青色短棒"以示区别，已按用户定调撤掉。
> 若将来 nearLink 有了自己的界面、需要与 NearDesk 在同一处并存时一眼区分，
> 规格内可动的那一档是**青色落点**（换到「缝隙」），在 `nearbrand.svg_wordmark` 上一个参数的事。
