# NearDesk 客户端操作与硬件工具箱

架构以 [NearDesk 客户端边界](../../ARCHITECTURE.md) 为准。现场不要求源码或 AI；桌面、文件、
设备操作和可选 Agent 协作属于同一工具箱。开发能力查询与统一主机操作见
[DEVELOPMENT.md](DEVELOPMENT.md)，本文保留独立 SDK 与发布工具配置说明。

源码和 AI 留在台式机。笔记本只运行 NearDesk 的执行端，以及已授权的 SSH/日志采集程序。
桌面 Agent 可执行远程命令、列目录、读取摘要，或调用 `fleet_collect_logs` 完成
“笔记本采集 → 完整文件回传 → 本地 SHA-256 校验”，随后直接分析返回的本地路径。

正式客户端已接入原生 NearDesk 设备 ID 的 Agent 通道，无需额外的 Agent 信令服务。
原生模式配置、Codex/DSH worker、文件下发、设备参数/固件任务与独立回读见 [远程开发任务](DEVELOPMENT.md)。

## 当前交付范围

- NearDesk 客户端已有 `--agent` 入口；普通用户的 UI/托盘进程可加载 `agent-host.json`。
  默认没有配置便不启动执行端，系统服务不自动加载此授权。
- 同一实现提供独立命令行验证工具，便于笔记本准备阶段验证；它不是必须安装的新服务。
- 小 RPC 由 fleet 提供。完整文件复用 `hbb_common/src/nearlink_stream.rs` 的可靠传输实现，
  包括 ACK/NACK、乱序重组、重传、流控和取消，没有第二套大文件可靠传输算法。
- 已实现完整二进制文件、128 KiB 数据块、断点续传、来源绑定、SHA-256 和长度校验。
  最终文件名只在校验通过后出现；已有同名文件不覆盖。下载目录需支持硬链接（如 NTFS/ext4）。
- 命令使用 Windows Job Object / Unix 进程组。Windows 子进程先挂起，再进入 Job，之后才执行。
  超时或父进程退出会清理后代，避免后代持有输出管道而让请求一直不返回。

**验证范围：**本机真实信令与加密 UDP 连接下的采集/下载/续传/权限检查及可靠流丢包测试；
原生 Agent 帧在本机 TCP 上的认证、完整性、并发、重连、上传及持久任务测试。
Windows x64 命令行产物由 Linux 交叉编译。原生 Win11 执行、正式 Flutter 客户端完整构建/安装、
室外热点和真实开发板仍待笔记本就绪后验收；这些结果不能由本机测试替代。

## 独立 SDK 模式的一次性准备

正式客户端优先使用 [原生设备 ID 配置](DEVELOPMENT.md#使用-neardesk-原生设备-id)。
以下独立验证工具的配置使用 **nearLink 信令服务**，不能填 NearDesk 设备 ID 或 hbbs 地址。
服务只交换地址和身份，文件/命令通过加密直连传输；不引入中继兜底，也不要求设置路由器端口映射。
实际热点能否直连必须现场验证。部署或改动外部信令服务器不包含在这次本地开发中。

用正式客户端时执行 `NearDesk.exe --agent ...`；用验证工具时执行 `NearDeskAgent.exe ...`。
以下以验证工具为例，示意的 `192.0.2.1:22116` 必须换成实际信令地址。

```powershell
# 笔记本：目录必须尚不存在，避免替换现有密钥。
.\NearDeskAgent.exe init-host C:\NearDeskAgent 192.0.2.1:22116 field-laptop
# 台式机：配置与下载目录保留在本机。
.\NearDeskAgent.exe init-controller C:\NearDeskController 192.0.2.1:22116 desktop
```

两个命令只生成本机密钥和空授权配置，并打印公钥；不会连接远程设备。
交换**公钥**后配置两端；私钥留在各自用户目录，不提交 Git、不发送给另一端。

笔记本的 `agent-host.json` 中为台式机公钥增加授权，例如：

```json
{
  "local_id": "field-laptop",
  "identity_file": "identity.pk8",
  "signaling_server": "192.0.2.1:22116",
  "controllers": {
    "填入台式机的64位十六进制公钥": {
      "sys": {},
      "fs": { "roots": ["C:/NearDeskAgent/collected"] },
      "term": {
        "allow_programs": ["C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"],
        "cwd_roots": ["C:/NearDeskAgent"],
        "default_timeout_ms": 120000
      }
    }
  }
}
```

授权 PowerShell 表示允许以当前用户身份运行 PowerShell 命令，`fs.roots` 只约束文件工具，
不构成 PowerShell 的沙箱。授权和目录由笔记本所有者明确配置；空 `controllers` 不允许任何控制者。

将 `scripts/Collect-DroneLogs.ps1` 放到笔记本 `C:\NearDeskAgent`，创建 `collected` 目录，
并准备笔记本本地 SSH 的 `aidrone` 别名、密钥和已核对的主机密钥。
采集脚本只读取日志；不停止飞控、不重启服务。建议读取已停止写入的日志，或在飞行结束后采集。
脚本保留上一次输出为 `.previous-<id>`，不自动清理历史日志。

台式机的 `agent-controller.json` 示例：

```json
{
  "connection": {
    "local_id": "desktop",
    "identity_file": "identity.pk8",
    "signaling_server": "192.0.2.1:22116",
    "connect_timeout_ms": 30000,
    "peers": {
      "laptop": { "peer_id": "field-laptop", "public_key": "填入笔记本的64位十六进制公钥" }
    }
  },
  "download_root": "downloads",
  "collections": {
    "flight": {
      "program": "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
      "args": ["-NoLogo", "-NoProfile", "-NonInteractive", "-File", "C:/NearDeskAgent/Collect-DroneLogs.ps1", "-OutputFile", "C:/NearDeskAgent/collected/flight-logs.tar.gz"],
      "cwd": "C:/NearDeskAgent",
      "result_path": "C:/NearDeskAgent/collected/flight-logs.tar.gz",
      "timeout_ms": 150000
    }
  }
}
```

身份路径和 `download_root` 的相对路径以配置文件所在目录为基准。先检查，再启动：

```powershell
# 各自机器执行对应命令；检查不访问网络。
.\NearDeskAgent.exe check-host C:\NearDeskAgent\agent-host.json
.\NearDeskAgent.exe check-controller C:\NearDeskController\agent-controller.json
# 笔记本验证执行端：Ctrl+C 结束。正常客户端可自动托管同一实现。
.\NearDeskAgent.exe host C:\NearDeskAgent\agent-host.json
```

正式 NearDesk 用户客户端可把配置放在自身配置目录的 `agent-host.json`，或通过
`NEARDESK_AGENT_HOST_CONFIG` 指向它。密钥文件旁的 OS 锁保证 UI、托盘和验证工具不会重复托管。
退出全部用户客户端进程后执行端退出；此功能不安装开机系统服务。

## Agent 接入和日常使用

向支持 MCP stdio 的 Agent 注册这个**台式机本地**命令：

```text
NearDesk.exe --agent mcp C:/NearDeskController/agent-controller.json
```

验证工具的对应命令是 `NearDeskAgent.exe mcp <controller.json>`。如果 Agent 运行在 WSL，
可使用 Linux 验证工具与 WSL 配置/下载目录，或在 Windows 互操作可用时启动 `.exe`；两端协议相同。
此过程不会在笔记本安装 AI 或复制源码。

工具 `fleet_collect_logs` 的调用参数：

```json
{"peer":"laptop","collection":"flight","destination":"C:/NearDeskController/downloads/flight-001.tar.gz"}
```

返回完整文件路径、字节数、SHA-256、续传字节数和采集命令结果，Agent 可在台式机继续解包分析。
每次使用新的最终文件名。采集命令失败或超时不会继续下载旧文件。

中断后对同一目标调用 `fleet_download_file`，避免重跑可能有副作用的命令：

```json
{"peer":"laptop","path":"C:/NearDeskAgent/collected/flight-logs.tar.gz","destination":"C:/NearDeskController/downloads/flight-001.tar.gz"}
```

续传会核对已下载前缀；远端源文件已变化时明确失败并保留部分文件，不拼接两次飞行的日志。
网络超时代表命令完成状态可能未知，不自动重发命令。

### 发布推送（任务31 S5）

`fleet_push_release` 把本机一个**已签名**的发布目录（`manifest.json` + `objects/<sha256>`）原样送进
每台目标机器的 `updates-incoming`。对端先写入临时目录、逐文件校验 SHA-256，全部到齐后原子改名为
最终发布目录；同名发布不会被覆盖。工具不负责签名或验签——信任来自发布者签名，收侧`Arrival::open`
用钉死公钥判定，**传输通道的身份不等于发布者身份**：

```json
{"peers":["laptop"], "release":"C:/NearDeskController/releases/release-1.5.33", "timeout_ms":60000}
```

返回逐台结果矩阵，每行含 `peer`/`arrived`/`files`/`bytes`（失败时还有 `error`）；某台不可达不会掩盖
其它台的结果。接收端必须已在 `agent-host.json` 中与发送端配对；发布落到对端身份文件所在目录的
`updates-incoming`（正式客户端就是它的配置目录）。

### 发布工具与审计（任务31 S5）

`agent-controller.json` 可选增加 `release` 段；缺省时三个发布工具仍出现在工具列表里，但调用
如实返回 `not_configured`：

```json
{
  "release": {
    "publish_program": "C:/NearDeskController/tools/publish.exe",
    "publish_args": [],
    "build_program": "C:/NearDeskController/tools/build.exe",
    "build_args": ["--profile", "host"],
    "release_root": "C:/NearDeskController/update-root",
    "audit_file": "C:/NearDeskController/release-audit.jsonl"
  }
}
```

- `publish_program`/`build_program` 必须是本机可执行文件绝对路径；agent 只以 **argv 数组**启动，
  不拼 shell、不读私钥。`publish_args` 是启动前置参数（例如解释器 + 脚本路径），`build_args`
  是构建器的完整参数。
- `release_root` 相对配置文件目录解析且必须已存在；`audit_file` 缺省为
  `<配置文件目录>/release-audit.jsonl`。
- `fleet_release_sign {source, version, sequence, kind, timeout_ms?}`：按
  `[source, version, --sequence N, --kind KIND, --root RELEASE_ROOT]` 调 `publish_program`
  （参数约定与仓库外 `工具/update-server/publish.py` 的 CLI 对齐），stdout 必须整段是一个
  JSON 对象并原样返回。`kind` 只接受 `host|strategy|wasm-plugin`；**宿主门禁由发布器在签名前
  自行执行**，工具既不代跑也不跳过。
- `fleet_release_build {timeout_ms?}`：按配置参数调 `build_program`，stdout 同样必须是一个
  JSON 对象。MCP 单次调用上限 600000 ms，完整宿主构建通常超过该上限；超时如实报 `timed out`，
  不谎报成功。
- `fleet_release_status {limit?}`：倒序读取审计尾部（默认 20 条，上限 200），返回记录数组与文件路径。
- 审计：`sign`/`build`/`push` 每次动作追加一行 JSONL（只追加，不重写，也不提供改写/删除工具）：
  `{session, action, at_unix_ms, args, outcome:{ok, error?}, release:{...}, peers_outcomes?}`。
  `session` 在 Agent 构建时生成并固定；`args` 是脱敏摘要，路径只保留末尾名字，push 的逐 peer
  矩阵进 `peers_outcomes`。审计写失败不吞：动作结果 JSON 里给 `audit_error`，动作本身仍返回。
- 未配置 `release` 时 push 没有审计目标，因此不写审计；配置后 push 也纳入审计。
- **发布器 stdout 契约**：工具要求 stdout 整段是一个 JSON 对象。仓库的 `工具/update-server/publish.py`
  已按该契约输出（`boundary gate: passed` 等进度行走 stderr，stdout 只有最终 JSON），因此
  `host`/`strategy`/`wasm-plugin` 三种发布都可直接用 `python.exe` + `publish_args=[publish.py]` 配置。
  换用其它发布器时必须让它保持同样契约：stdout 只放一个 JSON 对象。

### 逐机更新状态查询（任务31 S5）

`fleet_update_state {peers, timeout_ms?}` 只读查询指定机器**本机**的更新状态，逐机一行；
未知 peer 是 `not_registered` 行而不是整体错误。数据只来自 peer 身份文件所在目录
（正式客户端就是它的配置目录，与接收 push 的 `updates-incoming` 同目录）的真实文件，
读不到就报状态，不猜：

```json
{"peers":["laptop"], "timeout_ms":30000}
```

每行 `state`（`status` 为 `ok` 时）：

- `base`：读取所用的目录。
- `store`：`path`、`status`（`present` / `not_configured`（目录不存在） /
  `unknown`（有文件读不了））、`active`、`staged`。指针对象为
  `{sequence, digest, directory, version}`；`version` 只在能从
  `releases/<sequence>-<digest>/manifest.json` 的 payload 读到且 sequence 对得上时给出
  （store 只会把验签过的发布存进来，但本读取器**不重新验签**），否则**明确为 null**。
  `unknown` 时带 `error`。
- `runtime`：`status`（`present` / `absent` / `unknown`）、`paths`（检查过的目录：
  store 根与 `updates-runtime`，writer 与 follower 进程写的位置不同）、`receipts`
  （`runtime-<pid>.json` 运行回执的真实字段：`pid`/`host_version`/`sequence`/
  `release_version`/`component_version`/`activated_unix`）；解析不了的文件单独进 `error`。
- `inbox`：`path`、`status`（`present` / `absent` / `unknown`）、
  `pending`（还在等 worker 扫描的目录名）、`accepted` / `rejected`
  （已判定的目录名 + `verdict.txt` 内容）。

行状态沿用 fleet 分类：`ok` / `remote_error`（peer 明确拒绝，如旧版 agent 回
`unsupported_domain`，`error.code` 可分支）/ `unreachable`（链路或截止时间）/
`timeout` / `not_registered`。该工具不安装、不改动任何东西。

与 push 一样，读取状态只要求该 controller 已与本机配对，不需要 policy 里额外授权
（`update` 域不是可授权的 fleet 能力，也不会出现在 `Policy` 中）。状态是 **peer 本机文件的自述**：
被攻破的 peer 可以伪造自己的上报——这与任何远程健康报告一样，本工具提供的是"它说自己怎么样"，
不是远端证明。

### 分波升级 `fleet_rollout`（任务31 S5）

`fleet_rollout {peers, release, canary?, waves?, timeout_ms?}` 走 `nearlink-fleet` 的 S1
编排：canary 先行 → 波次按顺序 → 第一道门禁失败即停，后续 peer 记 `not_attempted`。
返回值**就是** `RolloutReport::to_json()`：

```json
{"peers":["laptop","desktop","bench"],
 "release":"C:/NearDeskController/releases/release-1.5.34",
 "timeout_ms":300000}
```

- `peers` 必须唯一；`canary` 缺省为 `peers` 第一台；`waves` 缺省为剩余 peer 一波。
  显式 `waves` 必须按顺序覆盖 canary 之外的**每一台恰好一次**；漏、重、含 canary
  都会在接触任何机器之前报参数错误。
- `deploy(peer)` = 复用 `fleet_push_release` 的上传路径把发布目录推进该 peer 的
  `updates-incoming`。推送前先读一次状态：该发布已在 `pending`/`accepted` 时不重复推送，
  直接算"已到达"（重跑同一轮不会退化成 deploy 失败）；"已到达"本身**不算**健康，是否成功
  仍由 verify 决定；状态读不到时仍正常推送。
- `verify(peer)` = 通过 `update.state` 读该 peer 状态，等待 `runtime` 回执中
  `sequence` 与 `release_version` 同时等于本次发布；`timeout_ms` 是**每台机器**
  "上传 + 等待换装确认"的总预算（不是整轮总时长）。客户端异步换装，所以：
  **装上了但还没跑新版本 → 失败**；等不到回执 → 如实失败，`health_error` 里带最后一次
  观察到的 store/active/staged/runtime 回执数与 inbox 摘要。`inbox.rejected` 出现该发布时
  立即失败并带上 `verdict`。
- verify 的目标 version/sequence 取自本机发布目录 `manifest.json` 的 payload（仅供比对；
  **不改变信任**：验签仍由收侧钉死公钥完成，工具既不签名也不替代验签）。
- 返回（`RolloutReport` 原样）：`completed`、`stopped_at`（`canary`/`wave-N`/null）、
  `attempted`、`succeeded`、`failed`、`not_attempted`、`stages[]`；每个 stage
  有 `stage`/`passed`/`rows[]`，每 row 有 `peer`/`status`/`elapsed_ms`/
  `installed`/`running` 或 `deploy_error`/`health_error`。
- 只有参数错误或**本机**发布目录错误（不存在、无 `manifest.json`、签名 envelope 里没有
  version/sequence）才是工具错误；peer 不可达、拒收、未换装都进 report 行，不影响其它行。
- 配置了 `release` 时整轮追加一行审计：`action=rollout`，
  `args={peers, release(目录名), canary, waves, timeout_ms}`，
  `outcome={ok, error?}`，`release={name, version, sequence}`，逐 peer 结果进
  `peers_outcomes`；审计写失败给 `audit_error`，不影响 report。

**已知边界（如实）**：

1. 状态读取只覆盖**每用户配置目录**形态：`<身份目录>/updates`（`Config::path("updates")`）、
   `<身份目录>/updates-runtime`、`<身份目录>/updates-incoming`。**managed 安装**
   （安装目录下 `.neardesk-update/` 纳管）的 store 在安装目录里，本工具读不到 ⇒ 报
   `not_configured`，不去猜、也不伪造；这类安装上的宿主换装无法由本工具验证，
   `verify` 会如实失败。
2. 运行回执只由**热组件**（L1 策略/Wasm，`record_runtime` 写 `runtime-<pid>.json`）与
   持有 store 的 writer 进程写；只有 `active.json`、没有任何运行回执的机器不会被算健康。
   宿主级换装的权威状态在 managed 安装状态里，本工具不读（同上一条）。
3. 对端自动更新关闭，或更新 worker 未运行时，发布只留在 `updates-incoming`；`verify`
   等满预算后失败——这是正确结果，不是工具缺陷。
4. 运行回执按 `sequence` **且** `release_version` 匹配本次发布：同一 version 换 sequence
   的旧回执不会被误认为新版本。
5. 旧版 peer agent 没有 `update` 域，会返回 `unsupported_domain`（行状态
   `remote_error`）；agent 协议尚无版本兼容承诺，机群升级前需统一 agent 版本。
6. 状态是 peer 自述（见上）：被攻破的 peer 可以谎报 active/回执。rollout 的门禁可防止
   "没装就算成功"，但不提供"peer 真的换了代码"的密码学远端证明；发布链的信任仍来自
   收侧钉死公钥验签（任务31 S2/S3）。
7. `deploy` 先读一次状态：已到达的发布（重跑同一轮）不再重复推送，直接算"已到达"，
   随后 verify 才决定是否健康；状态读不到时仍会正常推送。

### 文件通道会话语义（2026-11-22）

- 一次成功 handshake 只代表对端 SDK 接受了链路，不代表对端 agent 已把它装成正在服务的 session；
  文件通道因此有 app 级 `Ping`/`Pong`：`Remote::connect` 开流后先 Ping，等对端 agent 应答才返回，
  否则在 connect deadline 内重拨（此时未发出任何命令，重试安全）。
- 大文件传输不再被监听端 watchdog 误杀：根因与修复见任务31 的 2026-11-22 进度记录（输家 family 线程
  曾清掉赢家线程安装的共享 session）；`tests/transfer_stall.rs` 钉住「越过 watchdog 窗口后再传 3 MiB」。
- 兼容性：`Ping`/`Pong` 是新 wire frame，旧 agent 二进制会把它当非法帧（agent 协议尚无版本兼容承诺）。

## 开发验证

```bash
cargo test --manifest-path libs/neardesk-agent/Cargo.toml
cargo build --manifest-path libs/neardesk-agent/Cargo.toml --example agent --release
```

交付包另含 `neardesk-agent-linux-x64`，可直接作为台式机 WSL 的 MCP 控制端。
笔记本就绪后先执行 `powershell -NoProfile -File .\scripts\Verify-Windows.ps1`，运行包内
Windows 进程树/授权测试和本机加密连接的完整日志工作流；它不连接开发板、不修改用户配置。
通过这些检查后，再核对实际信令地址、配对公钥和 SSH 配置，进行两台机器与户外验收。

这个小 crate 直接编译维护中的可靠流源码，测试无须拉起整个 Flutter/视频编解码工具链。
`field_workflow` 使用本机临时信令和真实加密连接；100 MiB 性能基准保持原有的默认忽略状态。
