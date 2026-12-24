# NearDesk 架构与维护边界

## 同一个人在多台电脑之间工作

用户在家用电脑、办公室工作站和随身笔记本之间切换时，可以从当前电脑进入另一台的桌面，
让常用工作目录持续同步，临时发送文件，或者直接打开远程终端。每台电脑运行同一个
NearDesk 客户端。已配对的电脑用客户端身份识别，名称和地址用于显示与寻址。
直连、逐端授权和用户零网络配置适用于这五个核心场景（2026-11-27 用户确认）。

| 用户要做的事 | 哪一端负责什么 |
|---|---|
| 使用另一台自己的电脑 | 被控端采集画面并执行输入，当前端显示桌面。优先直连，允许借道时可由另一台自己的电脑协助建连和转发。 |
| 在几台电脑上使用同一工作目录 | 各端保存本机目录映射，按成员、同步方向及共同基线协调变更。冲突、文件占用和离线都影响何时收敛。 |
| 临时发送文件或文件夹 | 发送方创建传输任务，接收方选择落盘位置并返回结果。用户可独立使用快传，无需建立目录同步关系。 |
| 打开远程终端 | shell 和命令运行在所选电脑上，当前端传递键盘输入、显示输出。持续会话由远端终端服务管理。 |
| 用办公室的 AI Agent 调试现场设备 | 工作站保存源码、构建制品，现场笔记本访问接在本机的开发板。现场端检查授权、记录执行结果，工作站取回日志并核对回读。 |

现场设备访问依赖配对、授权、驱动、操作系统权限和设备实际状态。首次设置与工具准备
仍有产品化缺口。设备身份属于现场客户端的资源目录。

面向 Agent 的界面按 **发现、感知、行动、协调、元信息** 组织（2026-11-24 用户定）。
产品语义以[需求05](../需求/需求05-干净与AI友好.md#二续agent-界面的五类组织2026-11-24)为准；
现有 MCP 工具与缺口见[开发接口说明](libs/neardesk-agent/DEVELOPMENT.md#agent-界面的五类组织2026-11-24)。
五类目录由实际 MCP 工具定义生成；原生客户端已接入本机聊天、接收文件回执与事件的按需读取。
独立游标支持续读与缺口报告；`neardesk_wait` 与标准资源订阅接收新增信息，接收线程独立于命令线程。
跨进程观察聊天、文件回执和事件文件；空闲模型唤醒依赖 MCP 宿主调度，跨步骤预约仍未实现。

现场调试时，工作站构建制品并附上摘要。现场客户端执行授权操作并独立回读，工作站按游标取回日志和结果。现场工作目录存放制品、日志和任务状态；目录同步不应
默认复制可编辑源码仓库。用户明确选择协同源码时才使用对应同步范围。

## 运行层次与实际依赖

```mermaid
flowchart TD
    Human[用户] --> UI[Flutter 工作台与会话界面]
    AI[中心 AI Agent] --> MCP[MCP / CLI 适配]
    UI --> Session[NearDesk 身份 / 登录 / 会话 / 权限]
    MCP --> Tools[客户端工具目录与端点路由]
    Tools --> Local[显式授权的本机执行]
    Tools --> Native[原生客户端连接适配]
    Native --> Session
    Session --> Transport[直连策略 / 传输装配 / NearLink]
    Transport --> Peer[现场 NearDesk 客户端]
    Peer --> Grant[控制者身份与操作授权]
    Grant --> Runtime[任务 / 资源锁 / 进程与串口会话]
    Local --> Runtime
    Runtime --> Device[驱动 / 串口 / USB / SSH / 设备工具]
    Runtime --> Results[持久状态 / 日志 / 制品]
    Session --> Desktop[桌面与终端工具]
    Session --> Files[文件传输与同步协议]
    Tools --> Updates[签名发布与逐端更新]
```

图中 UI 与 Agent 仍有不同适配层，**尚未共享一份实时客户端目录**。新工作台读取既有
最近连接/收藏/局域网模型；MCP 读取原生控制器配置。`fleet_capabilities` 等 API 尚未接入
Flutter。不要把统一端点路由的局部完成写成全产品单一状态服务已经完成。

原生 Agent 使用 NearDesk 已有设备 ID、产品身份和端口通道；内层认证再次固定控制者公钥，
保护用户态 loopback 执行端。独立 SDK 模式仍用于嵌入/测试，不是用户必须另外安装的服务。
产品直连适配直接使用 NearLink `Link`，独立 SDK 路径经过 SDK；两者还没有统一连接策略结果。
`hbb_common` 仍含共享配置、信令与具体可靠帧实现，不是已经独立的纯协议 crate。

## 工具箱的职责与真实接线

| 工具/边界 | 当前实现入口 | 当前能力与边界 |
|---|---|---|
| 身份、登录、权限 | `src/client.rs`、`src/server/connection.rs`、`src/peer_history.rs` | 复用既有认证与设备记录；发现/收藏不等于授权 |
| 桌面、音视频、输入 | `src/server/video_*`、`src/client/video_queue.rs`、`libs/scrap` | 桌面块队列按代际和版本合并同位置的更新。队列丢块后通过完整画面恢复。 |
| 文件传输 | `libs/base/src/fs.rs`、Agent `transfer.rs` / `upload.rs` | 会话文件操作与制品传送各有接口；制品校验和续传不等于刷写完成 |
| 目录同步 | `src/sync/workspace.rs`、`mutation.rs`、Flutter `folder_sync_model.dart` | 各端保存目录映射，双向模式逐对同步。单向模式以定义者为参照，每一对按发起端换算方向。主界面进程退出后停止调度。 |
| 远程终端 | `src/server/terminal_service.rs`、Flutter `terminal_model.dart` | 每个终端有独立 ID 和输出解码状态。持久会话可在重新连接后恢复，回放和实时输出分开处理。 |
| 客户端操作与观察 | `libs/neardesk-agent/src/endpoints.rs`、`tools.rs`、`fleet_view.rs` | 同一解析器选择本机/远端、绑定身份、执行与解释错误；单次调用、批量观察和会话下载复用它 |
| 能力发现 | Agent `embedded/capabilities.rs`、`embedded/tools.rs` | `fleet_capabilities` 读取实际支持的开发工具、调用者资源范围和会话契约；旧端可拒绝，不能推断支持 |
| 现场运行时 | Agent `development.rs`、`embedded/session.rs` | 持久工作流、命令/串口/设备会话、请求去重、输出游标、资源互斥 |
| 硬件适配 | Agent `embedded/inventory.rs`、`board.rs` | 枚举、已授权串口与有限的 AIFPV/Betaflight 只读协议；其他调试/刷写通过配置的本机工具执行 |
| 人与 Agent 协作 | Agent `embedded/issues.rs`、`workers.rs` | 报障箱、可选已有 AI worker；现场不必安装 AI，问题文本不授予执行权 |
| 发布与升级 | `libs/neardesk-update`、`src/auto_update`、Agent `plugin_sync.rs` | 从静态源或联系人接收签名发布。编码器策略验证后热切换。主程序更新就绪时，工作区左下角可一键安装，也可等桌面空闲后自动安装。换装前由独立助手确认会话和文件任务已结束，启动健康检查通过后提交版本。 |
| GUI | `flutter/lib/desktop/pages/workspace_*` | 搜索、收藏、连接与入口；硬件/任务实时状态未接 API，不能显示虚构成功 |
| 安装与恢复 | `distribution/`、`libs/portable`、更新 helper | Windows 纳管安装/恢复；开发包启动检查与正式安装职责不同 |

`neardesk-agent` 和 `neardesk-update` 是独立可测试 Cargo 工作区，避免核心行为测试依赖 GUI/编解码器。
它们仍由主程序静态链接，不是另外一套产品。Agent 的可靠流/进程树目前通过 `#[path]` 复用既有源码；
这是编译期共享，不是独立稳定 ABI。今后提取 crate 必须同时验证两个消费者和构建输入，不能复制实现。

MCP 的 stdio 生命周期由 `neardesk-mcp-host` 持有，实际工具仍在 `NearDesk --agent mcp` 子进程内执行。
子进程退出后，在途请求返回 `completion_unknown`，未派发请求返回 `not_executed`；下一次调用重新握手，
只恢复已成功的只读资源订阅，不重放工具操作。协议或能力变化要求客户端重新初始化。
注册流程将守护程序按内容哈希缓存到用户配置目录，避免运行中的入口锁住正在升级的安装文件。
`NearDesk --agent mcp-registration` 返回同一注册材料；发行负载需包含
`cargo build --locked --release --manifest-path libs/neardesk-agent/Cargo.toml --bin neardesk-mcp-host`
生成的守护程序。缺少守护程序的旧负载继续使用原直接启动路径。

`fleet_device_logs` 串联既有设备只读会话、状态查询和归档校验下载，沿用原设备授权、请求去重与资源锁。
返回结果保留主机配置、会话启动、设备读取和归档下载阶段；下载中断使用原会话继续取文件。
联系人发现分别显示 SSH 配对和 Fleet 注册状态，未注册不表示主机离线，也不自动增加操作授权。

## 客户端寻址、授权与结果

`peer` 是兼容现有工具的客户端选择器。别名只查配置，不自动猜测同名机器；配置的公钥固定身份。
`local` 仅在显式配置本机执行时保留；未配置时仍可作为旧远端别名。本机与远端的项目工具共用
操作名、参数和执行器。本机支持范围不扩展到所有发布/升级/旧 Fleet 工具。

- `endpoints::Hosts` 是配置视图，解析不建立连接；`Endpoint` 承载身份和一次操作的路由。
- `Failure` 保留未注册、预算耗尽、本地拒绝、传输失败、对端拒绝、无效响应的区别。
  对端明确拒绝证明通道已到达；传输失败只能得到 `unknown`，不是主机关机或任务终止。
- 主机观察游标和会话下载都绑定同一客户端身份；更换本机状态目录/控制者身份后，不续用旧来源。
- `fleet_capabilities` 的工具清单来自同一 MCP 操作目录；支持的操作不等于调用者被授权，
  可用程序不等于设备存在，资源锁空闲不等于预留成功。每次执行仍重新校验授权。
- 本轮不改变既有消息格式或其他工具的成功数据结构；错误分类集中在适配边界，领域执行器继续返回结果。

身份、授权、受限路径、任务归属、签名根和更新恢复属于客户端可信底座。插件、报障文本、
远端返回值不能修改这些约束。配对不自动开启任意 shell、SSH 服务、串口写入或刷写权限。

## 团队服务的设计边界

团队服务处于[需求验证阶段](README.md#团队使用反馈)。现有配对、直连、自建信令和本地授权保持独立，
无需订阅校验。未来的集中管理可以汇总请求和结果，每台设备仍按本机授权执行。个人使用和自建部署
不依赖团队服务，屏幕、文件和终端内容不经过管理服务。

以收回外协人员权限为例，管理员需要逐台看到已撤销、待确认或失败。只有设备确认撤权后才能标为已撤销，
离线设备保持待确认，上线后再核对。复用现有设备身份、主机策略和审计记录，避免在服务端复制访问凭据。

## 生命周期与一致性

| 对象 | 所有者 | 断线/关闭后的语义 |
|---|---|---|
| 登录与桌面会话 | 单个产品连接 | 取消该连接的网络和临时资源 |
| 同步索引/块请求 | 单个 `SessionReplies` | 有界等待表；连接销毁立即断开等待者，超时/取消移除条目 |
| 硬件/命令长任务 | 现场客户端运行时 | 控制连接断开不自动停止；执行端重启后无法确认完成的记录为 `completion_unknown` |
| 输出与归档 | 原任务及原客户端身份 | 游标续读，截断显式报告；续传不会重新执行硬件读取 |
| 资源占用 | 执行端 OS 锁和会话 | 原始串口与设备协议共用串口标识，命令使用配置的资源名；查询不预留资源 |
| 升级代际 | 更新事务/活动守卫 | 有活动任务时不能换装宿主；运行回执确认实际代际，磁盘落地不代表正在运行 |

同步响应现在只能交给接收它的连接的等待表。同一数字 ID 在不同连接中互不影响，错误类型的
回复不取走等待者。每连接最多 128 个待答请求，使用 9,000,000 起的一百万个 ID，连接内不复用；
耗尽时明确要求新连接，避免迟到回复命中另一请求。`WireSyncPeer` 仅持弱请求句柄，不能延长连接寿命。
它是阻塞 API，调用方必须放在独立线程/`spawn_blocking`；不以另起等待线程掩盖调用线程仍被阻塞。
文件工作区的 `NativeFolderSyncRun` 经异步 FFI 公共接口创建独立同步线程，复用本连接的等待表。
配对保存在本机配置；页面切换不停止调度，暂停/退出关闭对应会话。双方需支持新增 mutation 报文。
拖放入口使用 OS 原生 `desktop_drop`，接收 Windows 资源管理器的文件/目录路径；头像和卡片均可接收。
发送使用登记过的文件传输 job，并等待真实完成/错误；接收目录在接收方用户态 CM 解析，避免落入 SYSTEM 的下载目录。
目录拖放先创建子目录（含空目录），再走既有文件块传输；接收目录设置在文件工作区。

串口资源键由 `Serial::resource_names` 唯一定义，设备协议、原始串口与状态查询共用。
Windows 名字忽略大小写；Unix 保留大小写并在可解析时使用真实路径。锁范围仍是同一执行端状态目录，
不承诺协调任意第三方程序或另一套独立运行时。外部命令须配置相同资源名，才能与串口/设备任务互斥。
启动工具时 OS/设备失败必须如实返回。

**不自动重放有副作用操作。** 提交与响应之间断线时查询原请求 ID；`accepted`、进程退出 0、
传输哈希通过、设备回读通过分别是不同事实。刷写/参数工作流只有独立回读匹配才 `verified=true`。
物理设备任务不能因主机失联自动迁移到其他机器。

## 连接、媒体和文件契约

以下保留既有实现的具体约束，供后续拆分和插件接入复用。媒体保持独立的队列、编码器和延迟预算，
不经过 JSON 工具层；逐帧路径不增加任务数据库或插件调用。编码器 provider 只接受自身支持的协商格式，
最终软件回退仍保留。手机热点/5G 的限制可能使直连失败；不承诺所有网络都可达，也不要求用户改路由器。

### 配置加载与诊断

装配链现在是 `config::load → RequestedComposition → compose → Report`。
解析层返回数据；装配层统一写入报告并记录日志，避免两个消费者看到不同事实。

| 输入 | 实际组成 | 诊断 |
|---|---|---|
| 文件不存在或没有 `mount` 字段 | 内置集 | 无加载错误 |
| `mount: []` | 空集 | 明确为用户指定 |
| 无法读取、JSON 损坏、`mount` 类型错误 | 内置集 | `Report.problem` 保留路径及原因 |
| 列表中夹杂非字符串 | 其余字符串指定的集合 | `Report.diagnostics` 保留忽略项位置 |
| 未知名字 | 逐项拒绝 | `Report.refusals` 列出目录可选项 |

配置解析保留历史语义：不修改名字、顺序、重复项、附加字段及版本字段的处理。
`version` 的严格校验需单独做配置迁移；不能在提取解析器时悄悄改变已有机器的组成。
`OnceLock` 仍只在首次使用时装配。修改组成文件后的进程内热加载尚未实现，用户设置读取则仍是动态的。

### 连接策略与传输出口

`connection_policy` 是产品约束，组成与偏好只能在允许的直连集合内选路。
发起端在 IP/域名快捷路径之前检查代理/强制中继意图；被叫端在创建会话传输之前检查。
冲突配置使连接明确失败，不改写用户配置，也不绕过代理。WebSocket 可承载信令，其旧
`force_relay` 提示只有配合明确的 full-ICE offer 才能按直连请求处理。

产品的服务器 TCP 中继请求、拨号和认证失败后的中继回退已删除。旧 `RelayResponse` 的报文类型仍保留，
用于兼容交换 IPv6 地址/WebRTC 应答；不消费其中的中继地址或 UUID 创建会话。
被叫端 nearLink 打洞尝试失败后，`nearlink-strict` 不再进入遗留传输回退。

Windows 手动远程桌面和文件传输支持借道一台已配对的个人电脑。B 连接 C 时，A 必须分别
为 B、C 开启「允许这台设备借道本机」和网络通道权限。借道默认关闭，「全部允许」不代为开启。
按设备 ID 和已验证公钥识别各端，云账号登录状态不授予转发权限。A 最多同时转发两条会话，
仅能拨打明确授权的配对端，不能再借道其他设备。转发期间每两秒复核权限和配对。

两段都可激活已有待机连接。B、C 互验签名，协商独立的端到端会话密钥。已配对的 B、C 可
通过这条加密通道交换 IPv6 地址并尝试直连，双方确认后释放 A。无法直连时，A 只转发密文，
C 仍须验证 B 的登录凭据和权限。首次连接的设备公钥仍需由原信令服务签名证明。
启用代理、强制中继、限定来源 IP 或要求 `nearlink-strict` 时不走借道路径。实现位于
`src/agent_bridge/peer_relay.rs` 及其子模块。

WebRTC 适配器使用 `new_direct`：本地 ICE 配置去掉 TURN，远端 SDP 和 trickle ICE 都拒收 relay
候选，复用缓存必须匹配 `All/Relay/Direct` 策略；产品两端及通用 `webrtc://` 拨号入口使用 Direct。
底层显式 `new(..., force_relay, ...)` 保留兼容接口，供通用库调用和既有测试使用，不是产品回退入口。
认证/会话交接前还要确认已选候选对为直连。未把候选声明当成对恶意对端实际网络拓扑的证明。
历史传输记录不代表当前热点/5G 部署的直连成功率。

设备身份适配由 `nearlink_transport/device_identity.rs` 负责：sodium设备种子/公钥转换成
引擎严格导入的PKCS#8 v2；维持原公钥，不生成新身份。坏长度、坏种子或不一致公钥明确失败。
这条边界必须运行真实导入回归，不能用“DER字节拼接看起来正确”代替验证。

### 可靠帧的资源所有权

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
- 编码后的 `BytesMut` 通过 `freeze()` 交接，避免 `to_vec()` 的第二次整帧复制；本轮未测量吞吐收益。

### 视频突发与提交计数

会话发送仍只有一个在途消息；`VideoSender` 在视频与其他待发消息之间轮转，避免音频、
剪贴板等持续填充其他队列时饿死视频。入站输入读取仍可在出站背压期间推进，各队列内部保持顺序。
`connection.rs` 只调用两处准入判断，状态属于发送器。

普通观看的 `VideoQueue` 允许 32 帧短时突发；新帧入队时仍检查 100 ms 队列年龄和
16 MiB 编码负载预算（单个超大原生帧沿用独占准入规则）。这些是过载判据，不是等待凑批的目标。
解码线程立即取可用数据，软件批次最多 4 帧；录制仍保留完整帧及原有背压。
真实过载仍丢弃受损预测链并等待关键帧。原 8 帧容量曾将 11 帧/1 ms 的完整 TCP 突发误判为过载，
触发远端重建并放大停顿。

T2 表示传输发送接口完成（历史 TCP 测量包括 flush 背压），不表示对端已收到。
T4 可记录一批中全部解码帧，T5 每次 UI 回调只记录最后一张实际提交的图像；
T5 不等于 GPU 呈现。回归范围、旧实现失败对照及实测见
[2026-10-10 验证记录](docs/diagnostics/2026-10-10-fps-stall-recovery/README.md)。

### 同步输入、失败与提交

`blocks.rs` 是块长、摘要形状和流式校验的唯一规则来源；`paths.rs` 定义同步报文允许的相对名字。
`scan/hash_blocks/load_index/IgnoreRules::from_folder` 返回 `Result`。
读取、目录遍历、规则加载、索引解析或非普通文件失败均中止本轮，不能以空目录进入 diff。
只有索引文件不存在才表示没有历史。新增 workspace mutation 请求/回复使用客户端专用 protobuf 的字段 22；旧字段和旧拉取 API 保持兼容。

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
新工作区流程校验落地后的双方内容后，才保存按主机/目录/方向隔离的 agreement。文件落地不是整目录事务；失败轮次可能已落地部分完整文件，
但不会报告成功或推进 agreement。真实断电后的目录持久性仍需专项验收。

**尚未封闭的边界**：safe_join 拒绝绝对路径、穿越、Windows 别名、内部状态路径和已存在的链接/junction，
但路径检查与操作之间仍有本地替换竞态；需要句柄相对 I/O。新流程在完整摘要校验后再次比较目标内容，变更则终止；写入在用户态 CM 中执行。
普通文件两端同时修改时由本轮控制端确定主文件，并在被覆盖端保存冲突副本。文件身份、大小和精确修改时间均与上次相同，只有一端字节改变时，双向同步从仍匹配的对端恢复，并归档可疑内容。单向发送和密文库在这种情况下保留两端数据，允许一次确认。接收端覆盖或同步删除之前，先在同卷的 `.neardesk-history` 留存并校验旧版。加密库按整库保存，包含配置、侧文件及空目录。重试先验证原始清单与归档内容，缺件时从仍能通过校验的版本补齐。

同步删除默认关闭。开启后按配对、设备、根目录和上次一致的文件身份校验删除凭据。Windows NTFS 日志提供按文件及父目录匹配的删除或移出记录，来源设备签发凭据，接收端复核当前版本并记录执行回执。双向同步中单个普通文件缺失且证据不足时，先继续同步无关文件，下一次完整扫描仍缺失就从另一端恢复。单向同步遵守原方向。异常批量删除或改写合并为一批供确认，清单变化后重新计算。一般空目录沿用原规则，加密库及拖放发送保留空目录。调度仍由定时扫描驱动。

## “一切都是插件”的落地边界

工具应有清晰能力声明、输入输出、授权、寿命和退出行为，宿主通过契约装配工具。
这不要求把身份、安全边界或每段热路径变成可下载代码，也不等于每个内置工具现在已能热换装。

当前动态更新只接入 `encoder-policy`（声明式 JSON / 受限 Wasm）；桌面、Agent 执行器、
设备适配与 Flutter UI 仍编译进宿主。`fleet_capabilities.delivery` 明确返回内置/需宿主更新。
点对点分发复用原发布签名、内容摘要和接收端校验；来源可信不替代发布者签名。
细节以 [更新核心](libs/neardesk-update/README.md) 为准。

后续插件扩展须先有真实的第二实现与回退路径，再引入版本化宿主 API；有副作用插件还须定义
活动锁、在途任务的归属、状态迁移与回滚。仅仅将文件拆成多个 crate 不是插件化完成。

## 本轮审查结论与剩余工作（2026-11-23）

本轮覆盖需求/架构/交付文档、依赖图、客户端启动与认证入口、传输装配、媒体边界、文件与同步、
Agent/MCP、硬件运行时、协作、升级与 GUI 接线。它是跨模块架构审查，不是所有上游代码/平台驱动
的逐行安全审计。保留并行未提交工作；未更改现场主机、硬件、云服务或发布状态。

| 发现 | 本轮结果 |
|---|---|
| 产品文档仍围绕办公远控和旧外部 MCP，未反映内置客户端工具箱 | 本文、README、开发接口文档更新；上游说明保留为上游参考 |
| 普通操作、批量查询与归档各自解析本机/远端和身份 | 共用端点解析与失败分类；本机归档也绑定实际本机执行身份 |
| 执行、观察缺少客户端真实能力自述 | 增加受授权范围约束的 `fleet_capabilities`，从已有工具目录生成清单 |
| 串口资源标识在三个入口重复，Unix 被错误折叠大小写 | 单一规则供执行和观察复用，显式区分 Windows/Unix 名称语义（本轮在 Windows 验证） |
| 同步全局等待表不归属于连接，ID 长期增长且关闭只能等待超时 | 按连接隔离、有界配额、弱句柄/RAII 回收、不复用 ID、关闭立即取消 |
| 文档仍说同步读块未实现、传输仍能回退中继 | 按代码纠正；文件工作区已补充持续同步入口（见上文） |

仍需完成：UI 与 Agent 客户端目录/授权入口统一；安装与首次配对的完整引导；设备配置包和工具/驱动
可用性检查；制品资源引用自动传送；更完整的设备插件装配；日志磁盘配额与保留策略；
户外断网、实际刷写/独立回读、跨机升级与回滚验收。不能把本地回环、单元测试或新接口当成上述实机验收。

## 验证与维护入口

规范工作树：`D:\projects\neardesk\nearDesk`。Windows 工具链与 MSVC 环境见
[工作区约束](../AGENTS.md)；当前 Windows x64 GUI 使用 Flutter 3.24.5；ARM64 配置单独维护。各自独立验证：

```text
cargo test --locked --offline --manifest-path libs/neardesk-agent/Cargo.toml
cargo test --locked --offline --manifest-path libs/neardesk-update/Cargo.toml
cargo test --locked --offline --release --features hwcodec,vram,flutter --lib sync::
cargo check --locked --offline --release --features hwcodec,vram,flutter --lib
flutter test --no-pub test/workspace_view_test.dart test/peer_avatar_button_test.dart
```

本轮 Windows 本地验证：Agent 109 项通过、1 项忽略；更新核心 63 项通过、2 项忽略；
`sync::` 筛选 50 项通过（48 项目录同步、2 项 HTTP 同步）。包含本机/回环远端的一致接口、
十执行端并行、授权隔离、断线任务恢复、响应串线防护与关闭取消。忽略项和实机验收不计为通过；
最终源码通过 Windows `hwcodec,vram,flutter` 生产特性编译检查；未生成安装包。
未运行 Unix 硬件、户外 5G、真实刷写或跨机部署验收。

历史审查和媒体/传输证据见 [2026-10-08 审查](docs/architecture-review-2026-10-08.md)、
[2026-10-09 验证](docs/architecture-validation-2026-10-09.json)及 `docs/diagnostics/`。
历史结果只证明其对应源码与环境，不能自动覆盖当前工作树。
正式交付必须绑定 NearDesk、NearLink 路径依赖、桥接生成物、工具链/特性与二进制哈希。


### Live media isolation and independent desktop blocks (2026-11-23)

> 办公场景后续设计见 [2026-11-24 办公场景全面改进方案](docs/core-tech-note/2026-09-17_decision_quality_first_uncapped_video.md#office-realtime-plan-20261124)：GPU 增量画布、无损文字、移动复用、区域修复与分阶段验收。该方案尚未实施，不改变下述已有能力的状态。

The recording muxer and filesystem run on a bounded worker (120 pending messages;
the 16 MiB byte budget also includes the in-flight write). Overflow or I/O failure stops the recording with an
explicit error; accepted data is finalized off the live thread. Recording no longer
pauses the connection receive loop. Decode overload also stops recording explicitly
before repairing the predictive stream. Shared capture can advance on any current
subscriber's credit; connection byte budgets and receipt windows remain independent.

Windows Flutter peers advertise `SupportedDecoding.desktop_blocks`. With auto codec
selection, all subscribers supporting it, a CPU monitor capture of at most 3840x2160
pixels and no recording, the host can send lossless 128x128 RGBA blocks. Each block
carries an independent version; each capture episode has a generation. Initialization
provides every block once. There are no periodic full-screen keyframes in this mode.
Pending updates merge by block before entering the existing authenticated, congestion-
controlled transport, preserving all changed regions and replacing superseded pixels.
Receiver batches validate completely before changing the visible canvas; generations,
bounds, duplicate blocks and bounded decompression are checked. Invalid pixel batches
request only affected independent blocks (all blocks for a missing initial surface).
Each connection repairs from its latest bounded cache through the same coalescing
mailbox and receipt window, without restarting shared capture; switching to video
clears this cache. Retries are not silently discarded by a timer.
The first eight display
indices are eligible. The full compressed surface is capped at 2 MiB; higher-entropy
surfaces or changed batches above 64 KiB fall back to the existing video encoder with
a fresh codec keyframe. Hardware
capture/encoding, explicit codec preferences, legacy peers, cameras and recording keep
the codec path. `disable-desktop-blocks=Y` disables the new host path.

This does not make NearLink/WebRTC unreliable or remove transport head-of-line waiting
for already admitted messages. It does not implement hardware cyclic intra refresh or
GPU scanout timing. T5 continues to mean UI submission, not screen presentation; a new
end-to-end live latency measurement is required before claiming a numerical improvement.


Regression surface of this port (existing paths):

| Existing source | Runtime change and reason |
| --- | --- |
| `src/server/video_service.rs` | Any active subscriber can advance capture; gated CPU block capture and notification draining; disk work moves off capture. |
| `src/server/connection.rs` | Per-connection block mailbox, authorized local repair and independent flow control. |
| `src/server/video_backlog.rs` | Independent blocks bypass predictive-reference loss; their mailbox owns their bound. |
| `src/client.rs`, `src/client/io_loop.rs` | Negotiate/render blocks, request local repair and report asynchronous recording failure without pausing receive. |
| `src/client/video_queue.rs` | Coalesce independent blocks; bound recording decode backlog and stop recording explicitly on overload. |
| `libs/scrap/src/common/record.rs` | Export the asynchronous writer and propagate muxer write failures. |
| `libs/base/protos/message.proto`, `libs/scrap/src/common/{mod,codec}.rs` | Add negotiated block format and capability; keep explicit codec preferences and old peers on the original path. |
| `libs/hbb_common/src/compress.rs` | Expose the existing bounded decompression function for untrusted block payloads. |
| `src/lib.rs`, `src/video_instrument.rs` | Register the block module and carry its capture PTS through existing timing taps. |
| `src/client/video_queue_tests.rs` | Verify the new recording policy and real queue coalescing alongside legacy predictive recovery. |

## AI Managed Host Bootstrap

The control-center layer now has an incremental Managed Host policy and audit surface in
`libs/neardesk-agent/src/managed_hosts.rs`. Its policy is separate from NearDesk's connection
configuration and from the user's SSH/Codex files. `neardesk_set_policy` changes only the
NearDesk-owned policy file. Trusted hosts are selected explicitly before any remote mutation.

The remote `development` grant can expose a Windows Bootstrap Engine with separate permissions
for SSH, firewall, Codex and key rotation. The engine uses the product-owned
`res/managed-host/Invoke-NearDeskManagedHost.ps1` script. It supports dry-run planning, elevated
identity checks, OpenSSH service/configuration work, administrator public-key and ACL handling,
named firewall rules, root-level Codex TOML edits, verification, backup-aware rollback and key
rotation that keeps the old key by default. Remote requests are authenticated by the existing
paired controller key and every controller action appends an audit record.

MCP entry points are `neardesk_managed_hosts`, `neardesk_get_policy`, `neardesk_set_policy`,
`neardesk_bootstrap_host`, `neardesk_verify_host`, `neardesk_rollback_host` and
`neardesk_rotate_keys`. The first slice verifies the host-local state through the NearDesk
channel. LAN, Tailscale and proxy SSH route matrices remain separate evidence and must be
verified by the controller before a host is reported fully end-to-end healthy.
