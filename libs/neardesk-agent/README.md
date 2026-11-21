# NearDesk 远程 Agent 与实飞日志回传

源码和 AI 留在台式机。笔记本只运行 NearDesk 的执行端，以及已授权的 SSH/日志采集程序。
桌面 Agent 可执行远程命令、列目录、读取摘要，或调用 `fleet_collect_logs` 完成
“笔记本采集 → 完整文件回传 → 本地 SHA-256 校验”，随后直接分析返回的本地路径。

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

**验证范围：**本机真实信令与加密 UDP 连接下，完整采集/下载/续传/权限检查及可靠流丢包测试。
Windows x64 命令行产物由 Linux 交叉编译。原生 Win11 执行、正式 Flutter 客户端完整构建/安装、
室外热点和真实开发板仍待笔记本就绪后验收；这些结果不能由本机测试替代。

## 一次性准备

连接配置中的地址必须是已经可用的 **nearLink 信令服务**，并非随意填写的 NearDesk 桌面 ID
或传统 hbbs 地址。此适配器当前使用 nearLink SDK 的信令协议；未自动把它接入旧 hbbs 的配对 UI。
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
