# nearDesk 架构与维护边界

本文描述当前源码和演进边界。产品约束以工作区
[规格书 §1](../需求/规格书-办公远控产品v1.4.md) 为准；实施状态见
[架构审查记录](docs/architecture-review-2026-10-08.md) 与
[任务25](../任务/任务25-架构审查与维护边界重构.md)。审查发现的缺口不代表已实现能力。

## 当前依赖与实际调用

```mermaid
flowchart TD
    UI[Flutter 界面与模型] --> FFI[flutter_ffi / ui_session_interface]
    FFI --> Session[client / server::connection]
    Session --> Rendezvous[rendezvous_mediator 信令协调]
    Session --> Adapter[nearlink_transport 会话接入]
    Adapter --> Engine[nearlink-engine::Link]
    Session --> Stream[hbb_common::Stream]
    Stream --> Reliable[nearlink_stream 可靠帧适配]
    Reliable --> Engine
    Session --> Media[video_service / video_qos / video_sender]
    Media --> Codec[scrap 编解码与采集]
    Session --> Files[base::fs / sync::wire]
    Files --> Sync[sync::scan / diff / apply]
    MCP[nearlink-mcp] --> SDK[nearlink-sdk]
    SDK --> Strategy[nearlink-strategy]
    SDK --> Engine
```

图中的 nearDesk 接入路径直接调用 `Link`，并未经过 SDK 的策略解析和记录闭环。
`hbb_common` 当前同时拥有共享配置、信令协议、具体传输和 nearLink 依赖；它还不能被视为
一个完全独立的协议基础库。两点都是现状，不应被文档中的目标分层掩盖。

## 维护时按职责定位

| 边界 | 当前入口 | 应负责 | 应交给其他层 |
|---|---|---|---|
| 展示与用户动作 | `flutter/lib/`、`src/flutter_ffi.rs` | 展示状态、提交用户意图、管理视图寿命 | 连接竞速、协议重传、文件一致性 |
| 会话 | `src/client.rs`、`src/server/connection.rs` | 对端认证、权限、会话生命周期、服务订阅 | 编码器实现、磁盘扫描算法、传输内部窗口 |
| 信令 | `src/rendezvous_mediator.rs` | 地址与握手信息交换 | 承载会话内容 |
| 产品连接约束 | `src/connection_policy.rs` | 拒绝代理绕过与强制中继；直连失败如实失败 | 网络套接字、候选生成 |
| 连接尝试 | `src/nearlink_transport.rs` | 产品设置、候选地址、认证后的链路交接 | 视频、文件、UI 状态 |
| 能力装配 | `src/transport_composition.rs` | 目录、挂载、设置与组成的交集、诊断报告 | 授权替代、会话创建 |
| 配置输入 | `src/transport_composition/config.rs` | 读取与解析、保留默认/显式空集/错误的区别 | 日志副作用、插件挂载、用户设置读取 |
| 可靠帧 | `libs/hbb_common/src/nearlink_stream.rs` | 分帧、重组、背压、重传、关闭 | 决定用户是否授权或产品是否允许中继 |
| 媒体 | `src/server/video_*`、`src/client/video_queue.rs` | 采集节拍、字节预算、丢帧恢复、编码选择 | 连接身份、文件同步 |
| 同步算法 | `src/sync/scan.rs`、`diff.rs`、`apply.rs` | 完整索引、三方差异、受限目录内提交 | 直接读 UI、按对端报文绕过校验 |
| 同步编排与协议 | `src/sync/session.rs`、`wire*.rs` | 轮次、对端接口、报文到领域数据的校验 | 把网络失败当成成功或空目录 |
| Agent 面 | `../nearLink/crates/nearlink-mcp` | 本地诊断、受限配置操作、如实报告能力 | 任意特权、未实现动作的成功声明 |

同步模块已经包含 S2 协议适配；只有其算法子模块与网络解耦。不要把整个 `sync` 模块称为
“无传输依赖的纯内核”。备份、云盘应复用确认过的块与文件提交能力，不能复用尚未闭环的成功语义。

## 必须保持的契约

- **信令与会话内容分开**：产品会话入口只准入直连，TCP中继回退已删除，WebRTC使用Direct策略；
  组成目录没有 `relay` 本身不构成这个保证，必须维持实际拨号与候选准入约束。
- **身份在交接时验证**：底层加密握手不能代替会话对端身份与用户授权。
- **设置与组成取交集**：配置能移除能力，不能重新启用用户关闭的能力。
- **关闭有所有者**：会话拥有连接尝试、后台线程、排队字节及句柄的寿命；关闭不应依赖再收到一包数据。
- **背压覆盖全部持有数据的层**：有界 channel 后接无界容器仍然是无界；拥塞窗口不等于内存预算。
- **未知不等于空**：扫描失败、损坏索引、未取到对端响应必须保留失败，不能被 diff 当成删除证据。
- **诊断描述实际生效状态**：不能只打印失败日志，再让结构化报告声称没有问题。

## 配置加载与诊断

装配链现在是 `config::load → RequestedComposition → compose → Report`。
解析层返回数据；装配层统一写入报告并记录日志，避免两个消费者看到不同事实。

| 输入 | 实际组成 | 诊断 |
|---|---|---|
| 文件不存在或没有 `mount` 字段 | 内置集 | 无加载错误 |
| `mount: []` | 空集 | 明确为用户指定 |
| 无法读取、JSON 损坏、`mount` 类型错误 | 内置集 | `Report.problem` 保留路径及原因 |
| 列表中夹杂非字符串 | 其余字符串指定的集合 | `Report.diagnostics` 保留忽略项位置 |
| 未知名字 | 逐项拒绝 | `Report.refusals` 列出目录可选项 |

此次重构保留历史解析语义：不修改名字、顺序、重复项、附加字段及版本字段的处理。
`version` 的严格校验需单独做配置迁移；不能在提取解析器时悄悄改变已有机器的组成。
`OnceLock` 仍只在首次使用时装配。修改组成文件后的进程内热加载尚未实现，用户设置读取则仍是动态的。

## 连接策略与传输出口

`connection_policy` 是产品约束，组成与偏好只能在允许的直连集合内选路。
发起端在 IP/域名快捷路径之前检查代理/强制中继意图；被叫端在创建会话传输之前检查。
冲突配置使连接明确失败，不改写用户配置，也不绕过代理。WebSocket 可承载信令，其旧
`force_relay` 提示只有配合明确的 full-ICE offer 才能按直连请求处理。

产品的 TCP 中继请求、拨号和认证失败后的中继回退已删除。旧 `RelayResponse` 的报文类型仍保留，
用于兼容交换 IPv6 地址/WebRTC 应答；不消费其中的中继地址或 UUID 创建会话。
被叫端 nearLink 打洞尝试失败后，`nearlink-strict` 不再进入遗留传输回退。

WebRTC 适配器新增 `new_direct`：本地 ICE 配置去掉 TURN，远端 SDP 和 trickle ICE 都拒收 relay
候选，复用缓存必须匹配 `All/Relay/Direct` 策略；产品两端及通用 `webrtc://` 拨号入口使用 Direct。
底层显式 `new(..., force_relay, ...)` 保留兼容接口，供通用库调用和既有测试使用，不是产品回退入口。
认证/会话交接前还要确认已选候选对为直连。未把候选声明当成对恶意对端实际网络拓扑的证明。
本次没有远端抓包验收，也没有据此宣称新的直连成功率。

设备身份适配由 `nearlink_transport/device_identity.rs` 负责：sodium设备种子/公钥转换成
引擎严格导入的PKCS#8 v2；维持原公钥，不生成新身份。坏长度、坏种子或不一致公钥明确失败。
这条边界必须运行真实导入回归，不能用“DER字节拼接看起来正确”代替验证。

## 可靠帧的资源所有权

`nearlink_stream/lifecycle.rs` 管发送预算和 worker 取消，主模块继续管理分片与重传，
`nearlink_stream/tests.rs` 集中网络与生命周期回归。协议格式没有改变。

- 每个出站帧在编码分配前申请预算，排队和等待 ACK 时持有同一份 RAII reservation；
  累计 ACK、取消或丢弃释放预算。上限为 **16 MiB 编码数据预算、128 帧**，含保守的每帧4字节头预算。
  这是出站队列/重传数据的预算，不是整个进程 RSS；不包括等待预算的当前输入消息、调用方的原始消息副本、接收缓存或分配器/元数据开销。
- ACK 不申请帧预算，所以耗尽预算不会阻断释放预算的消息。
- `send_bytes` 成功只表示入队；丢弃流会取消待发数据，不保证刷完后关闭。
  `set_send_timeout(0)` 关闭入队超时，非零值约束预算和 channel 等待，不是对端 ACK 时限。
- 流 Drop 或任一 worker 退出会取消另一 worker；阻塞 channel 等待可被唤醒，socket 读取按25ms片段检查取消。
  不在 Tokio 线程上 join。`Link::recv` 的空闲超时不是对端死亡证明。
- 编码后的 `BytesMut` 通过 `freeze()` 交接，移除了此前 `to_vec()` 的第二次整帧复制；未测量吞吐收益。

## 视频突发与提交计数

会话发送仍只有一个在途消息；`VideoSender` 在视频与其他待发消息之间轮转，避免音频、
剪贴板等持续填充其他队列时饿死视频。入站输入读取仍可在出站背压期间推进，各队列内部保持顺序。
`connection.rs` 只调用两处准入判断，状态属于发送器。

普通观看的 `VideoQueue` 允许 32 帧短时突发；新帧入队时仍检查 100 ms 队列年龄和
16 MiB 编码负载预算（单个超大原生帧沿用独占准入规则）。这些是过载判据，不是等待凑批的目标。
解码线程立即取可用数据，软件批次最多 4 帧；录制仍保留完整帧及原有背压。
真实过载仍丢弃受损预测链并等待关键帧。原 8 帧容量曾将 11 帧/1 ms 的完整 TCP 突发误判为过载，
触发远端重建并放大停顿。

T2 表示传输发送接口完成（本次 TCP 测量包括 flush 背压），不表示对端已收到。
T4 可记录一批中全部解码帧，T5 每次 UI 回调只记录最后一张实际提交的图像；
T5 不等于 GPU 呈现。回归范围、旧实现失败对照及实测见
[2026-10-10 验证记录](docs/diagnostics/2026-10-10-fps-stall-recovery/README.md)。

## 同步输入、失败与提交

`blocks.rs` 是块长、摘要形状和流式校验的唯一规则来源；`paths.rs` 定义同步报文允许的相对名字。
`scan/hash_blocks/load_index/IgnoreRules::from_folder` 现在返回 `Result`。
读取、目录遍历、规则加载、索引解析或非普通文件失败均中止本轮，不能以空目录进入 diff。
只有索引文件不存在才表示没有历史。已有所有调用点已更新；线上的 protobuf 字段未改变。

扫描每次重新读取并逐块计算摘要，不再信任 size + 秒级 mtime；时间戳即使被恢复也不复用旧摘要。
这增加未改文件的读取成本，在具备可靠文件系统变更日志前优先保证一致性；尚未测量大目录扫描耗时。
文件摘要与完成校验使用128 KiB块缓冲；摘要索引本身仍随块数增长，但受统一配额约束。
`limits.rs` 规定每份索引最多100,000文件、1,048,576块、8 MiB路径文本；每路径4096字节、64层。
本地JSON快照最多64 MiB，读取/解码/写入均有限制；解码时就拒绝重复键或过大的集合，
而非完整分配后才检查。协议转换在克隆对端摘要之前准入。任何超限都是整轮错误，绝不截断为缺文件。
缺失/多余摘要、错误摘要形状、重复报文路径、非法相对路径会被拒绝。
内部状态文件名及标记按ASCII大小写不敏感识别，扫描与远端索引准入使用同一规则，
防止`.SYNC-IGNORE`等名字在Windows上访问本地状态。这不解决一般文件名的Unicode/文件系统别名。
写块前检查偏移和精确块长；空文件显式创建零长 partial，无需请求不存在的块。

索引使用同目录独占临时文件、flush/sync_all、rename 替换；失败保留旧索引并使报告失败。
先持久化本地扫描快照，再写 agreement。文件落地不是整目录事务；失败轮次可能已落地部分完整文件，
但不会报告成功或推进 agreement。真实断电后的目录持久性仍需专项验收。

**尚未封闭的边界**：safe_join 拒绝绝对路径、穿越、Windows 别名、内部状态路径和已存在的链接/junction，
但路径检查与操作之间仍有本地替换竞态；需要句柄相对 I/O。`WireSyncPeer::read_block` 仍明确未接网络，不能把单机同步测试当成产品跨机同步完成。

编码器 provider 只接受自身支持的协商格式，最后才执行软件回退，默认 AV1 可到达 AOM。
另一会话在 `select` 接入了自动更新 mask；2026-10-09已在保留该钩子的实际Cargo测试程序中
重跑8项通过。更新器自身发布、回滚和界面验收仍由任务24负责。

## 演进顺序

1. 可靠帧预算/取消与同步失败传播已接入并通过定向回归；继续完成路径句柄边界和最终整库集成。
   路径预检不是消除 TOCTOU 的证明，已有单机回归也不能替代跨机验收。
2. 直连产品策略已覆盖拨号、信令被叫、TCP中继、TURN和代理冲突；补部署信令版本及真实跨机验收。
   遇到必须经代理的旧配置应如实失败，不能静默绕过用户的代理策略。
3. 将 `client` 中的连接尝试与 `server::connection` 中的协议分派按职责提取，保持认证入口唯一。
4. 连接尝试形成类型化结果，再让 nearDesk 与 Agent 面消费同一份策略和结果。
5. 可靠帧稳定后再从 `hbb_common` 提取具体传输适配；同步语义稳定后再决定是否拆独立 crate。

每步都先写边界的行为断言，再迁移一个实际调用方。没有第二个消费者的接口不提前泛化，
不为拆目录增加 trait、动态分派或第三方依赖。保持媒体热路径上的分配、锁与日志成本可见。

## 构建与验证入口

源码规范树是 `D:\projects\neardesk\nearDesk`，构建使用 Windows 工具链与 MSVC 环境，
具体环境遵循工作区 [AGENTS.md](../AGENTS.md)。当前 CI 的 x64 Flutter 版本为 3.24.5；
ARM64 有独立版本配置，不能把 x64 版本窗口直接套到全部平台。

在已加载 `vcvars64.bat`、已设置 `VCPKG_ROOT` 和 `LIBCLANG_PATH` 的 Windows 命令行执行：

```bat
cd /d D:\projects\neardesk\nearDesk
python build.py --flutter --hwcodec --vram --print-features
cargo test --release --locked --offline --features hwcodec,vram,flutter --lib transport_composition::
cargo test --release --locked --offline -p hbb_common --features webrtc --lib nearlink_stream::
cargo test --release --locked --offline --features hwcodec,vram,flutter --lib sync::
cargo test --release --locked --offline --features hwcodec,vram,flutter --lib encoder_composition::
cargo build --locked --offline --features hwcodec,vram,flutter --lib --release
```

最新结果见[2026-10-09验证JSON](docs/architecture-validation-2026-10-09.json)：相关回归150项通过、
1项原有100 MiB基准忽略，不是整个仓库测试套件或性能结论。最终同步模块另行复测41项通过，
覆盖根包测试编译之后补上的内部文件名大小写规则；这些重复测试没有再次计入150项。
最终源码的Rust库Release构建成功，保留并行更新器、编码器钩子和FFI改动。
两树93个变动源码/清单输入在最后一次构建前后哈希一致；这不是完整可复现构建清单。
较早检查点保存在[2026-10-08记录](docs/architecture-validation-2026-10-08.json)。

本会话没有重建Flutter界面、交付出包、部署或跨机验收；代码树有并行WIP，不能归为单一提交的产物。
任务24的r20产物早于本次设备身份修复，不包含最终修复；后续交付必须重新构建并绑定新源码。

运行文件系统测试时，本会话默认 Windows TEMP 返回访问拒绝；只为测试进程将 TEMP/TMP
设到 `target/architecture-test-tmp` 后通过，不修改机器级环境或用户目录权限。

交付记录至少同时绑定：nearDesk 源码、nearLink 路径依赖源码、桥接生成物及生成工具版本、
特性清单、构建命令、二进制哈希。只有 nearDesk 提交号不足以复现跨仓库路径依赖的构建。
