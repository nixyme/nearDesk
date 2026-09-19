# 多台 Mac mini agent 的标签式桌面管理

## 结论

采用已有 Flutter 多会话架构作为管理员端，强化远程桌面标签的身份、生命周期、输入切换和每个视图的显示提交调度。Sciter 便携版保持原路径，不能将其单会话全局状态直接当作多桌面容器。目标设备包含多台 Mac mini；当前验证环境是 Windows x64 管理端，macOS 构建和真机并发容量尚待验证。

## 背景

用户需要同时连接多台 agent 电脑，直观看到桌面并通过 tab 切换。既有性能要求继续适用：操作响应实时性 > 保底帧率 > 画质 > 高帧率；硬件优先、软件兜底；原生远端分辨率、默认收缩、不增加固定帧率上限。多会话不能以开发机资源推断可分发设备的能力。

## 为什么难

- Sciter 的 CUR_SESSION / VIDEO 为进程全局状态，直接嵌入多个窗口会混用会话。
- 原 Flutter 标签控制器关闭后台页时可能改变当前设备；复用已有连接时未调用激活回调；固定 100 ms 的延迟切页容易提交过期选择。
- 远程页面保持存活，不能依赖 dispose 释放后台页的按键；晚到的 initState 回调不能抢占新页。Offstage 只隐藏绘制和鼠标命中，后台 RawKeyFocusScope 的自动焦点仍可能抢占前台输入。
- 原页面缓存只按标签数量更新，关闭一台并打开另一台且总数相同时可能保留旧页面。
- 同一远端可以有多个显示器窗口。输入焦点是全局单目标，画面可见性必须按 UI session UUID 分别记录。

## 已拒绝方案

- 给 Sciter 全局会话直接套 tab 外壳：无法保证输入和视频归属。
- 隐藏页直接断开或无条件丢弃压缩帧：前者需要重连，后者会破坏帧间参考。
- 后台固定限为若干 FPS：违反不添加固定帧率上限的约束，本轮不采用。
- 用单个当前输入会话 ID 判定所有窗口可见性：会误停另一个仍然可见的窗口。
- 以 32 个模拟标签测试宣称支持 32 台 Mac 并发：测试没有真实连接或性能证据。

## 最终策略

1. 标签身份以设备 key 保持；关闭后台标签保留当前设备，关闭当前页选择最近的剩余页，重复打开同一设备复用其页面。
2. 选择在当前帧结束后生效，使用递增选择版本和设备 key 校验，移除旧的固定 100 ms 延迟。页面初始化也校验当前选择。
3. 远程专用 Stack + Offstage 直接以设备 key 标识子项，所有请求连接的页面均挂载并保留；只有选择页可见；后台 ExcludeFocus 拒绝自动及显式焦点请求，TickerMode 关闭。支持一次打开多台设备及标签总数不变的替换，隐藏页不接收鼠标命中。
4. 每个远程视图同步可见状态。隐藏视图跳过 RGBA、像素纹理、GPU 纹理提交；连接和视频解码参考链保留。恢复可见后重置显示类型并请求该视图的显示器刷新，重复显示通知不重复请求。
5. Windows/Linux 标签失去选择时释放按键和焦点；macOS 保留已有焦点所有权和全屏恢复策略。

## 当前默认值 / 参数

- 已有 enable-open-new-connections-in-tabs 未被用户关闭时默认启用。
- render_suspended 默认 false，未使用新接口的现有调用方保持原行为。
- 后台资源策略只暂停显示提交；网络接收、解码以及音频策略未在本轮改变。不宣称已完成多会话 CPU/GPU 总预算控制。
- 不改变协议、源分辨率或帧率策略；不引入新的产品依赖。

## 代码 / 配置 / UI 触点

新增远程专用 remote_tab_controller.dart、remote_tab_view.dart、Flutter 标签回归测试、Rust flutter/view_visibility.rs。必须改动的已有路径：

| 既有文件 | 行为变化与必要性 |
| --- | --- |
| flutter/lib/desktop/pages/remote_tab_page.dart | 启用远程专用控制器和页面容器，防止选择回调激活已关闭或非当前页。文件传输等其他标签控制器不变。 |
| flutter/lib/desktop/pages/remote_page.dart | 全桌面平台监听标签变化、通知视图可见性、释放后台输入并约束初始化激活时机。保留 macOS 原有焦点保护。 |
| src/flutter.rs | SessionHandler 添加默认 false 的暂停标志；在既有显示提交位置检查可见性。Sciter 不编译这条路径。 |
| src/flutter_ffi.rs | 新增同步可见性入口，界面直接更新自己对应视图。 |
| flutter/lib/web/bridge.dart | 添加兼容空实现以维持 Web 编译接口；Web 不启用新显示调度。 |
| flutter/pubspec.lock | 解析到仓库指定的 Flutter 3.24.5 SDK 及 flutter_test 锁定依赖；pubspec.yaml 未修改。 |

## 验证

- Flutter 3.24.5：10 项 widget 测试通过；覆盖 32 个模拟桌面全部挂载一次、后台动画停止、快速切换、关闭后台页、重复打开、同数量页面替换和真实 Flutter 键盘事件的焦点归属。测试不创建网络会话。
- Windows Rust flutter/hwcodec/vram：225 项定向测试通过、0 失败；5 项原有显式忽略的基准未运行。包括新增 6 项视图可见性测试及视频队列、连接、网络探测、自适应资源、硬件优先回退、NV12 转换回归。
- 发布动态库已构建成功，SHA-256：bea45385c0d716b26099ed4bdb6a2e2fd6b94cbdb65e4e269ffd145470fdad58。PE 导出确认包含 wire_session_set_view_visible。
- Dart 定向静态检查：0 error、0 warning、4 项既有 deprecated_member_use 提示（background / WillPopScope），未修改这些无关调用。
- Windows Flutter 外壳 r14 发布构建成功。对正式交付目录中的 rustdesk.exe 执行 --version / --build-date，分别返回 1.5.0 / 2026-09-18 18:30，退出码均为 0。核验 15 个 PE 文件的运行库依赖；完整目录共 94 个文件。这里只做命令行冒烟，没有声明原生 GUI 或真实远端连接验收。

新增焦点测试先在无 ExcludeFocus 的版本复现失败（选中的 mini-c 没有主焦点），再验证修复：首次批量挂载只允许当前桌面获取焦点；后台 requestFocus 无效；切换释放旧页焦点；三个键盘事件分别仅交付当前 mini-c、mini-c、mini-b。该检查不替代各平台原生键盘钩子的真机测试。

生命周期测试实际捕获并排除了两个容器风险：PageView 在尾部新增时可能在跳转前提前创建并销毁页面；Flutter 3.24.5 的 IndexedStack 会给 children 套无 key 的 Visibility，设备重排后内层 key 不足以保留对应 State。最终直接给 Stack 的 Offstage 子项设置设备 key；测试确认其余会话不重建。

## 最终交付及回归面复核

- WSL 原件：/home/tao/projects/rustdesk2/dist/rustdesk-fleet-admin-20260918-r14-x64-portable.zip
- Windows 副本：D:\projects\rustdesk2\dist\rustdesk-fleet-admin-20260918-r14-x64-portable.zip
- 压缩包大小：33,486,458 bytes；SHA-256：8071c12c4e7ce0c6e1f2aad9d0fcfb56a77ce91e97e2f637f66bd2927b0d16df。
- 完整运行目录、ZIP 及旁置 .sha256 均已导出；94 个运行目录文件逐一 SHA-256 校验一致。旧版本产物保留，新版使用不可覆盖的 r14 文件名。
- 最小化复核以会话开始时的文件快照为基线，确认只有上表 6 个既有源/依赖文件变化，各项变化直接用于多桌面容器、输入切换、可见性提交或必要的 SDK 依赖解析；无格式清理或无关路径重构。新增逻辑集中在远程专用模块。
- 桥接生成物同步新增 session_set_view_visible 接口（Rust/Dart 及平台头文件），由既有工具生成。未新增协议字段、后台帧率限制或产品依赖。
- 共享标签控件、窗口管理器、pubspec.yaml 和 ui_session_interface.rs 与本轮开始时的快照一致，保留其他会话已有修改。
- r13 最终审查中发现并复现了后台焦点问题；建议使用已修正的 r14。10 项界面测试及其源文件指纹、225 项 Rust 回归日志、构建/冒烟/运行库与导出校验已在本轮验证记录中核对。

## 构建环境记录

源代码始终来自 /home/tao/projects/rustdesk2/rustdesk。Windows 辅助目录只交付产物。

- 使用 Flutter Windows 3.24.5、Dart 3.5.4，SDK 位于本次 Windows 临时目录；Windows Dart 无法正常解析 WSL 扩展 UNC SDK URI，因此 SDK 本身不放 WSL。项目源码没有复制到 Windows。
- 桥接工具 1.80.1 的 commands.rs 错误地把 \?\UNC 前缀直接截掉；只在 /tmp 中复制的工具源码修复 UNC 转换并重新编译，未改动全局 Cargo registry。
- Windows 原生工具不能跟随 Linux 创建的插件符号链接。构建专用的 Windows/Linux ignored .plugin_symlinks 目录使用依赖文件硬链接，并仅在本次临时 Flutter 工具启用 RUSTDESK_WSL_PLUGIN_DIRS；未修改项目插件源码。
- 采用仓库 CI 指定的 rustdesk/engine Windows x64 引擎和 Flutter 3.24.4 下拉过滤补丁，仅作用于私有临时 SDK。引擎 ZIP SHA-256：ec8cabf36ee4ff24c8d98de25b00e70781eb03876265aee84d0fe554a110036e。

依赖准备已完成：先在 PowerShell 内将 DistroRoot 规范化为不含 \. 的完整路径，再使用本次 SDK 源码运行 flutter pub get --offline。Windows/Linux 插件目录均预先准备；生成 Windows 插件注册文件后，flutter build windows --release --no-pub 才能运行。不要在插件注册文件尚缺失时把 --no-pub 当作完整构建准备。

## 何时重新评估

取得真实 Mac mini 与管理员设备后，测量 4/8/16 台动态桌面下的 CPU/GPU、内存、带宽、前台输入与切换恢复延迟。若解码成为瓶颈，再实现可协商的后台订阅暂停/恢复关键帧或解码预算；不得把直接丢帧当作可恢复暂停。macOS 硬解/显示、屏幕录制与辅助功能权限仍需 Apple Silicon 真机验收。任何超越竞品的结论需要相同网络与硬件下的对照测量。
