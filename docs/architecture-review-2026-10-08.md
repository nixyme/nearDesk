# 2026-10-08 架构审查

## 范围与证据边界

本次检查工作区约束、两个 Cargo 工作区的主要依赖、nearDesk 启动与会话入口、nearLink 接入、
可靠帧传输、传输/编码器装配、同步核心与协议、Flutter 快传生命周期及本地 Agent HTTP 面。
重点是依赖方向、资源寿命、失败语义和实际接线，不是对每个上游/平台文件的逐行安全审计。

本文按日期保留实施检查点；2026-10-08的“待验证/未实施”描述不是最新状态。
当前实现见[ARCHITECTURE.md](../ARCHITECTURE.md)，最新验收见
[2026-10-09验证JSON](architecture-validation-2026-10-09.json)及文末续作记录。

首次静态审查时命令被 `AskForApproval is set to Never` 拒绝；本轮权限已恢复，
已核对两树 Git 状态并执行归档脚本（没有可归档的新完成任务）。nearDesk 初始 HEAD 为 `035475e`，
nearLink 为 `213e2fe`，两树均有并行会话的未提交改动。本会话未提交、部署、操作测试对端或停止用户会话。

验证记录见[JSON](architecture-validation-2026-10-08.json)。已验证检查点的 Cargo 测试入口：
配置装配18项、编码器8项、`sync::`过滤器39项通过（同步模块37项）；可靠流13项通过。
带 `hwcodec,vram,flutter` 的 Rust 库 Release 构建成功。100 MiB基准仍忽略，没有性能基准结论。

中途另一会话加入 `neardesk-update` 并修改编码器入口，锁文件曾未配套；之后锁文件补齐，
已完成当时真实入口的重新验证。收尾再次发现更新器、编码器入口和FFI变化，见JSON中的前后哈希。
**最新整个工作区仍未验收**；保留通过的检查点，不用旧哈希冒充之后的代码。

## 高优先级发现与本轮状态

以下“证据/触发/影响”保留首次发现的机制，具体修复状态看各节末尾；不能把原问题描述当作当前实现。

### R1 — 禁止中继尚未成为所有传输出口的约束

- 证据：`src/nearlink_transport.rs::Mode::Prefer`、
  `src/client.rs::request_relay/create_relay`、
  `src/rendezvous_mediator.rs::create_relay`、`src/common.rs::connect_relay_server`，
  以及 WebRTC 的 TURN 路径。
- 触发：直连失败、强制中继、代理或部分 WebRTC 失败分支。
- 影响：产品要求“信令 + 直连”，实际代码仍能选择经服务器承载内容的路径。
  `CATALOGUE` 没有 `relay` 的测试只证明目录没有这一项，不能证明运行时禁止中继。
- 重构边界：集中产品连接策略，调用方只消费决策；分别覆盖发起端和被叫端。
  保留用户代理意图；不允许用“强制直连”绕过已有代理策略。
- 验收：模拟直连失败/代理/force-relay/TURN，断言无会话内容进入中继，同时返回明确失败原因。

### R2 — 可靠帧发送队列的背压被下游无界容器消解

- 证据：`libs/hbb_common/src/nearlink_stream.rs::Sender::run/handle/pace`。
  `run` 持续 `try_recv`，`handle(Frame)` 无条件压入 `flight: VecDeque<FlightFrame>`；
  拥塞窗口只限制 `pace` 的已发送字节，不限制 `flight` 持有的全部帧。
- 触发：生产者持续入队，而 ACK 停滞或对端消费显著慢于生产。
- 影响：128 项 channel 本身有界，但被持续搬入的 flight 不受总字节预算约束。
  上游可能误以为 `send_bytes().await` 已构成端到端背压。
- 重构边界：帧持有字节预算覆盖 channel + flight；ACK/取消保持独立可达，
  不能仅停止读取共享消息队列，否则 ACK 也会被堵住。
- 验收：慢消费/停止 ACK 时内存达到固定上界，发送者被阻塞；恢复 ACK 能继续，关闭能释放预算。

**本轮 R2**：已用16 MiB/128帧的 RAII 预算覆盖 channel + flight；ACK 不申请帧预算。
预算耗尽、ACK恢复、超时不入队、关闭释放的回归通过。此上限不是整个进程 RSS。

### R3 — 可靠流缺少会话关闭到后台线程的明确取消路径

- 证据：同文件 `NearlinkStream::open` 启动两个脱离的线程；接收线程持有 `reader_to_sender`，
  空闲时不断处理 `Link::recv → Ok(None)`，只在交付数据失败或读错误时退出；未实现 `Drop` 取消。
  `nearlink-engine/src/link.rs::recv` 明确把静默超时作为正常值返回。
- 触发：丢弃空闲的 NearlinkStream，且网络不再送来可交付帧或读错误。
- 影响：接收线程继续持有 socket 和发送 channel，发送线程可能继续等待，固定端口不能及时释放。
- 重构边界：流所有者发出关闭信号，两个 worker 在有界等待中退出；不要在 Tokio 线程同步 join。
- 验收：空闲关闭、发送堵塞关闭、重连各自能在约定时间内回收线程和端口。

**本轮 R3**：已增加共享取消信号和 worker 退出 guard；满队列等待可取消，Drop 不同步 join。
空闲关闭、发送堵塞、接收队列满、取消待发送及端口重新绑定通过。关闭会丢弃尚未确认的排队数据。

### R4 — 同步路径校验没有证明文件操作留在同步根内

- 证据：`src/sync/apply.rs::safe_join` 只拒绝 `..` 字段，计算出的 canonical root 随后被丢弃。
- 触发：Windows 盘符绝对路径、根内指向根外的链接/重解析点，或文件操作前路径被替换。
- 影响：仅靠当前字符串检查不足以约束远端索引导出的写入/删除目的地。
- 重构边界：文件操作使用明确的受限根目录；拒绝非相对路径，处理 Windows 前缀/重解析点，
  不能把一次 canonicalize 当成消除了检查与使用之间的竞态。
- 验收：Windows/Unix 的越界、链接、缺失目录及替换竞态测试；根外哨兵文件始终不变。

**本轮 R4（部分完成）**：新增统一相对路径规则，拒绝盘符/UNC/穿越/别名/内部状态路径，
预检现存 symlink/reparse point；Windows junction 根外哨兵测试通过。
**仍未消除本地路径替换竞态**，没有把 canonicalize 包装成安全能力；句柄级 I/O 仍待实现。

### R5 — 同步把“不知道”压成了“没有”，且状态持久化失败不会使轮次失败

- 证据：`src/sync/scan.rs::walk` 遇到目录读取错误直接返回，逐项错误也可被跳过；
  `hash_blocks/load_index` 失败返回空值；`session.rs::sync_folder` 忽略 `store_index` 的错误。
  `diff.rs::diff` 则把已达成一致后某侧缺项解释为删除。
- 触发：权限变化、文件占用、磁盘故障、损坏索引，随后交换不完整扫描结果。
- 影响：扫描失败可能进入删除判断；索引没存下来时，报告仍可显示轮次成功。
  这是数据一致性问题，不能只增加日志。
- 重构边界：引入包含完整性/失败路径的扫描结果，只有完整扫描可参与删除判定；
  文件提交、索引落盘及轮次成功必须形成一致的提交顺序。
- 验收：注入拒绝访问和索引写失败，不能删除另一端文件，也不能推进 agreement 或报告成功。

**本轮 R5**：扫描、规则、哈希、索引读取改为显式 Result；不完整观察不能进入 diff。
索引临时写入并原子替换，缓存/一致性记录写失败进入报告错误；冲突备份失败阻止对应覆盖。
已验证扫描/规则失败不传播删除，写入失败不推进 agreement。非整目录事务，也未作断电验收。

### R6 — 对端同步索引缺少形状校验，哈希还依赖整文件入内存

- 证据：`src/sync/wire.rs::from_wire` 直接接受 size/blocks；
  `apply.rs::complete` 按 `peer_blocks` 的长度切片，未先验证块数与 size 一致；
  `scan.rs::hash_blocks` 和 `complete` 都使用 `std::fs::read`。
- 触发：块数多于文件大小所需时，切片可能越界；块数少时，不能证明全部字节经过校验。
  大文件使扫描/验证的内存占用随文件大小增长。
- 重构边界：协议入口把报文校验为有效索引，明确大小、块数、摘要和路径上限；
  逐块读写和校验，共享同一份块布局计算。
- 验收：空文件、边界块、额外/缺失块、超大 size、重复路径、途中截断；大文件峰值内存有固定预算。

**本轮 R6**：共享 blocks 模块校验摘要形状、块数、块偏移及精确长度；协议入口拒绝重复路径和非法索引。
内容扫描/完成校验使用128 KiB缓冲，摘要向量仍随块数增长。空文件、短读、截断、多余数据与非法布局回归通过。
尚未建立整份索引的全局数量/内存配额。

### R7 — 默认编码器选择中 AV1 被无条件的 VPX 回退遮蔽

- 证据：`src/encoder_composition.rs::PROVIDERS` 中 VPX 排在 AOM 前；
  `VpxProvider::provide` 始终返回 Some，AV1 请求也被映射为 VP9；`select` 返回首个 Some。
- 影响：默认链下 AOM 不会被选中，协商结果和选择结果不一致。
  现有测试分别检查 provider 或“总能返回”，没有断言默认链在 AV1 请求下返回 AOM。
- 重构边界：将“是否支持协商格式”和“最终兜底”分开；诊断显示有效选择。
- 验收：对每种 CodecFormat 断言默认实际选择、硬件不可用回退和配置移除结果，随后做编解码联调。

**本轮 R7**：VPX 只接受 VP8/VP9，最终软件回退移到 provider 链之后；默认 AV1 到达 AOM。
8项编码器测试在mask首版接入后通过。收尾该入口又改为直接传EncoderRequest，
新钩子与更新器/FFI改动尚未整体验证；双方改动都保留。未做真实 GPU/对端编解码联调。

### R8 — Agent 能力与产品连接路径断开，本地 HTTP 边界还不完整

- 证据：nearDesk 清单只直接引入 nearlink-context，经 hbb_common 引入 engine，
  `nearlink_transport` 直接拨 Link；`nearlink-mcp/src/http.rs::read_request` 只保留 Content-Length，
  未校验 Host/Origin，处理器允许写策略；每个连接创建一个线程且读取无超时。
- 影响：Agent 修改 SDK 策略不等于改变 nearDesk 真实拨号；环回监听本身不足以完成浏览器请求边界，
  慢请求也可能长期占用线程。此处是静态缺口判断，未执行浏览器攻击复现。
- 重构边界：复用[任务23](../../任务/任务23-客户端Agent面进场与配网闭环.md)，
  先完成 HTTP 请求边界与资源限制，再嵌入产品；连接策略/结果需要一个产品级消费接口。
- 验收：合法本地调用与恶意 Origin/Host、超长请求、慢请求；策略修改后真实拨号可观测变化。

**本轮 R8**：继续归任务23；本会话没有修改 HTTP/SDK/拨号 WIP。收尾检查仍可看到遗留中继分支及 HTTP 每连接线程。

## 维护性发现

| 编号 | 证据与影响 | 处理状态 |
|---|---|---|
| R9 | `transport_composition` 加载错误只打日志，`Report.problem` 永远为 None；字段契约与实际输出冲突 | 配置模块共18项通过，含8个新增回归 |
| R10 | 共享 `hbb_common` 无条件依赖具体 nearLink 引擎，nearDesk 同时有设置、组成、环境变量和代理/回退分支 | 目标边界写入 ARCHITECTURE.md；未移动 crate |
| R11 | 主文件把多个职责集中在一起：`server/connection.rs` 8204 行、`client.rs` 5986 行、Flutter `models/model.dart` 4348 行（本次读取时） | 行数用于定位，不作为机械拆分理由；按连接尝试/认证/服务分派分步迁移 |
| R12 | `src/auto_update.rs` 有实现，但本次搜索未发现模块声明或外部调用；首次读取时活动入口仍是 `mod updater` | 任务24在本轮期间新增独立 crate 和接线；当前依赖锁及Windows编译通过，更新器功能验收归任务24 |
| R13 | 多处入口文档仍写 Flutter 未安装、身份未换装、hbb_common 是子模块；nearLink README 仍宣称中继兜底 | 本次纠正已核对的入口；历史验收记录不改写 |
| R14 | nearDesk 的 nearLink path 依赖跨仓库；r19 构建记录还包含另行拷入的被忽略桥接文件 | 后续交付须绑定两树源码与生成物，单提交号不足；本次未重建或校验旧包 |

## 已实施的边界重构

`src/transport_composition/config.rs` 独立负责读取/解析；不创建 Context、不读用户设置、不打日志。
`RequestedComposition` 保留 requested names、整文件拒绝原因、部分忽略项。
装配层将这些事实合入既有 `Report`，只从这一份报告产生诊断日志。

没有增加 crate 或第三方依赖。默认集、显式空集、挂载目录、配置文件名、缓存生命周期及设置交集规则保持原有语义。
既有 `compose_for_test(Option<Vec<String>>)` 入口保持不变。版本字段严格校验留作明确迁移，不混进本次提取。

新增测试覆盖：缺失/不可读文件、缺失/空 mount、损坏 JSON/错误字段形状、部分错误元素、名字原样保留、
历史附加字段，以及装配后完整保留 fallback 原因和忽略项。

**可靠帧**：提取 `nearlink_stream/lifecycle.rs` 管理预算和取消；主模块继续处理协议；测试移到
`nearlink_stream/tests.rs`，测试代理也随用例关闭。`Stream::set_send_timeout` 接到真实的入队期限。
编码后的 `BytesMut::freeze` 移除了第二次整帧复制，没有以此声称已测得吞吐提升。

**同步**：新增 `blocks.rs` 和 `paths.rs`，所有磁盘/协议入口使用同一块布局和相对路径规则。
`scan/hash_blocks/load_index/IgnoreRules::from_folder` 的返回值改为 Result，并更新全部既有调用点。
原 protobuf 字段保持；不合法的旧索引现在明确失败。空文件无需块请求即可落地。
大小与秒级 mtime 的缓存粒度仍可能漏掉同秒同大小改写，列为后续一致性工作。
`WireSyncPeer::read_block` 仍未连接实际网络，不能把核心回归当作跨机产品功能完成。

**编码器**：保留 provider 次序和既有软件兜底能力，拆开格式支持与最终回退，日志记录实际选择。
收尾发现该文件已有并行会话的新策略钩子；双方改动均保留，没有用旧文件覆盖新入口。

## 执行记录与边界

| 检查 | 结果 | 说明 |
|---|---|---|
| Git 状态、归档脚本 | 已执行 | 两树都有 WIP；归档脚本幂等、无新增归档 |
| Debug Cargo 配置测试 | 依赖编译失败 | MSVC C 编译含 `-Z7`，切换已知 Release 配方，不修改依赖源码 |
| Cargo Release `transport_composition::` | 18通过 | 初始检查点；含新增8项 |
| Cargo Release `nearlink_stream::` | 13通过，1忽略 | 忽略项为原有100 MiB基准；源码之后未被修改 |
| 根包 Cargo `sync::` 首次重试 | 暂时解析受阻，随后恢复 | 另一会话加入更新器依赖后补齐锁文件；未改写其依赖 |
| 检查点 Cargo 测试程序 | 配置18、编码器8、sync过滤器39通过 | 同步模块37项；合并更新器钩子后的真实入口，测试进程使用项目TEMP |
| 检查点产品 Rust 库 Release | 通过 | `cargo build --release --locked --offline --features hwcodec,vram,flutter --lib`；没有出包或部署 |
| Windows真实模块定向验收 | 同步37通过，编码器8通过 | 使用初始通过的 Cargo 依赖指纹，以 `rustc --test` 直接包含源码；没有替代或 mock业务模块 |
| 定向验收后源码哈希核对 | 发现编码器变化并重测 | 对两树81个变动源码/配置输入核对，收尾检测到4个文件再变；见JSON，最新整体验收未闭合 |
| 格式/差异检查 | 见验证JSON | 只记录本会话路径，不归属其他会话改动 |

定向入口/响应文件/日志保存在 `target/architecture-*`。Release依赖含 LLVM bitcode，定向编译启用 thin LTO。
默认Windows临时目录在本会话返回访问拒绝（含提权重试）；只对测试进程设置项目 `target/architecture-test-tmp`
为 TEMP/TMP 后文件系统测试通过。未更改机器级权限。这个临时入口是本机补充验证，不替代 Cargo整库构建。

下一步：在并行更新器/编码器/FFI改动稳定后重跑最终整体验收；
用句柄级文件操作封闭 R4，处理mtime缓存粒度和同步索引配额；
协调连接改动后统一 R1；R8 跟随任务23，并补跨机/媒体验收。随后才提取稳定的会话/传输接口。
任务25保持进行中，不能宣称项目已整体重构完成，也没有本轮交付二进制。


## 2026-10-09 续作：直连出口、快照语义和索引准入

### 本轮实施

- R1：集中产品代理/强制中继准入，覆盖发起端快捷连接和被叫端；删除 TCP 中继协商/拨号/服务入口及认证失败中继回退。
  保留旧响应报文中的直连候选交换；不据报文名字判断实际数据路径。被叫端 nearLink 打洞失败在严格模式下停止回退。
- R1：WebRTC 增加 Direct ICE 模式，过滤本地 TURN URL、远端 SDP/trickle relay候选，缓存按完整策略复用。
  产品及 `webrtc://` 通用入口使用 Direct；旧通用构造 API 保留 All/Relay 兼容性。
  显式代理/强制中继不被静默改写。运行中的已有会话不受源码改动影响。
- R5：去掉以大小和秒级mtime复用摘要的缓存假设；`scan(root, rules)` 明确扫描当前内容。
  `sync`索引现在是上次扫描快照，`agreed`仍是差异判断历史。原始文件为真源；旧缓存不参与内容判断。
  每次读取未改文件的成本增加，后续优化必须依靠可靠变更记录，不能退回不可靠时间戳判定。
- R6：新增统一索引配额；磁盘读取、serde集合解码、扫描、哈希、协议克隆和快照写入都准入。
  重复快照键、文件/父目录同名、过深路径拒绝。编码大小与逻辑配额分别限制，避免JSON转义使自己写出的快照不可读。

### 回归影响面

| 原有路径 | 必要变化与兼容影响 |
|---|---|
| `client.rs` / `rendezvous_mediator.rs` | 连接不能通过中继变成成功；保留信令类型和允许的直连候选，冲突设置明确失败 |
| `server.rs` / `common.rs` | 删除仅供会话中继使用的连接函数；同区其他会话的无关改动保留 |
| `nearlink_transport.rs` / `lib.rs` | 修正默认模式文档、声明产品策略模块；不改引擎协议 |
| `hbb_common::webrtc` / `socket_client` | 增加Direct准入及缓存隔离，通用WebRTC端点不走TURN或绕过代理；显式旧构造保留 |
| `sync::scan/blocks/limits/paths` | 重新读取真实内容，资源超限变为错误；持久化集合也受限，原JSON字段/protobuf字段不变 |
| `sync::session/wire/apply/mod` | 跟随扫描接口和快照语义，协议转换先验证再复制；落地注释不再声称mtime碰撞不可能 |

### 保留的边界

R4句柄级受限文件操作尚未实现，预检后的本地路径替换仍有竞态；另需处理系统相关的大小写/Unicode别名。
Windows应以目录句柄逐段打开并拒绝重解析点，Unix使用目录描述符相对操作；
两者都不能继续采用“检查绝对路径后再按该路径写入”的模式。
API依据：[Microsoft NtCreateFile](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntcreatefile)、
[FILE_RENAME_INFO](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_rename_info)、
[Linux openat](https://man7.org/linux/man-pages/man2/openat.2.html)。这只是后续设计依据，不是已通过的竞态验证。

实时网络同步块读取、Agent策略进入产品及真实跨机/媒体矩阵仍归原任务边界。
本轮单机测试不能替代这些验收。最终数量与哈希以2026-10-09验证JSON为准。

兼容性复核：上游 [rendezvous_server.rs](https://github.com/rustdesk/rustdesk-server/blob/master/src/rendezvous_server.rs) 的 TCP RelayResponse 分支按 socket_addr 转发，并在 id 存在时附上公钥；转发本身不依赖非空 UUID/中继地址。这支持保留该报文作直连候选信封的实现选择，但不是对当前部署信令版本的实机验证。


### R15 — 定向回归发现 nearLink 设备身份编码不可被引擎接受

原适配器把sodium密钥的前32字节包装成无公钥的PKCS#8 v1，再传入ring严格`from_pkcs8`。
真实Cargo nearLink接入测试返回`BadIdentity`：这是既有接入缺陷，说明编译通过不能证明nearLink实际被选中。
已将转换提取到`nearlink_transport/device_identity.rs`，按PKCS#8 v2包含同一设备公钥，
检查sodium密钥长度和尾部公钥，并继续由ring校验种子与公钥一致性。
不生成新密钥、不写设备配置，也不换成unchecked导入。独立模块测试2项通过，实际Cargo接入回归9项全部通过。
该行为依据已安装ring 0.17.14的`ec/curve25519/ed25519/signing.rs::from_pkcs8`及其版本约束。

收尾还统一了同步内部名字的ASCII大小写规则：扫描和远端路径准入都拒绝内部状态别名。
真实同步模块41项重测通过，包括混合大小写partial/index路径；没有据此关闭R4的句柄竞态与一般文件名别名问题。

### 最终验证（2026-10-09）

| 范围 | 结果 |
|---|---|
| 根包实际测试程序 | 配置18、编码器8、连接策略2、客户端竞速17、信令8、nearLink接入9、sync过滤器43项通过 |
| hbb_common实际测试程序 | WebRTC32、可靠流13项通过；100 MiB基准1项忽略 |
| 最终同步源码补充复测 | 41项通过；覆盖最后的内部名字大小写修正，直接包含真实模块，不计入上述150项两次 |
| 最终源码Rust库Release | `hwcodec,vram,flutter`构建通过，DLL为41,343,488字节；SHA-256见验证JSON |
| 输入与差异检查 | 两树93个变动源码/清单输入构建前后哈希一致；定向rustfmt及改动路径diff检查通过 |

本轮完成实现与单机验证的边界包括R1直连策略、R5内容扫描语义、R6索引配额和R15设备身份适配，
并重新验证此前配置、编码器及可靠流改动。未引入新依赖，未提交、推送、打包或部署。
R4句柄级文件系统隔离、任务20同步网络接线、任务23 Agent策略进入产品、实际对端/媒体/信令版本验收
以及大目录扫描成本测量仍未完成。大型会话职责拆分须在这些调用边界稳定后继续，任务25保持进行中。
任务24的r20不包含最后设备身份修复；本次构建没有改写其包和manifest。
