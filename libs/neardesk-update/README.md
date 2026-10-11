# nearDesk 更新核心（首个落地：编码器策略插件）

这个 crate 管理可信发布、不可变暂存目录、激活事务和受限 Wasm 运行时。
`src/auto_update.rs` 管理客户端调度和运行中的代际切换；`encoder_composition::select`
消费已准备好的策略。下载成功、磁盘激活指针与当前进程执行版本是三个不同状态。

**目前可热更新 `encoder-policy` 一个组件：声明式 JSON 或真正执行的 Wasm 代码。**
它决定新建编码器时哪些硬件候选应跳过，不替换正在运行的编码器，不进入逐帧路径。
自动行为仅检查、验签和下载；用户点击“立即更新”或“回退到上一版本”才改变运行版本。
宿主 EXE/DLL 和 Flutter UI 使用完整 `host` 包，由独立 Windows helper 在整台安装无活动时换装、
重启并验证启动心跳。此能力要求先通过首次安装工具登记签名基线和独立恢复任务；未纳管的
旧安装只暂存宿主包，显示 `staged-unsupported`。驱动和其他任意插件没有热卸载能力。
代码已接线，实际两端安装、宿主更新和真实会话跨版本验收尚未完成。

## 发布契约

外层 JSON 为 `{"payload":"<原始 JSON 字符串>","signature":"<Ed25519 签名十六进制>"}`。
签名直接覆盖 payload 的 UTF-8 字节，不重排字段、不依赖跨语言 JSON 规范化。
公钥编译进客户端；清单不能替换公钥。发布器见工作区 `工具/update-server/`。

payload 字段：

| 字段 | 语义 |
|---|---|
| `schema` | 当前为 1 |
| `sequence` | 大于 0，发布时单调递增；用于防重放，不是 SemVer 排序的替代品 |
| `version` | 发布版本，SemVer |
| `platform` | 当前客户端使用 `windows-x86_64` 等 OS/架构组合 |
| `expires_unix` | 新发布接收截止时间；已经生效的本地组件离线运行不受其影响 |
| `minimum_host_version` | 可选，仅完整宿主发布可声明；启动确认后推进安全下限，后续发布不能降低 |
| `components[]` | `id`、`version`、`kind`、`host_api`、`host_version`、`requires`、`files` |
| `files[]` | 相对组件根的 `path`、`sha256`、精确字节数 `size` |

`host_api=1`，`host_version` 和 `requires` 使用 SemVer 范围。依赖必须全部在同一发布中满足。
当前热加载能力只接受一个 `encoder-policy` 组件和一个文件；清单无法自行授予热加载能力。
路径验证拒绝遍历、Windows 设备名、大小写别名、ADS、文件/目录冲突与链接/重解析点。
清单上限 1 MiB；单文件 512 MiB，发布总量 2 GiB / 4096 文件；热策略单文件另限 256 KiB。

## 编码器策略 ABI

声明式策略：`{"schema":1,"remove":["vram","hwram"]}`。只允许这两个名字，不接受未知字段。

Wasm 二进制导出：

```text
neardesk_abi() -> i32                          // 必须返回 1
encoder_mask(codec, width, height, flags) -> i32
```

codec：VP8=0、VP9=1、AV1=2、H264=3、H265=4、其他=5。
flags：bit 0 为 GDI，bit 1 为 portable service，bit 2 表示已有 GPU adapter。
返回 0..3：bit 0 去掉 VRAM，bit 1 去掉 HWRAM。插件不能增加候选、重新排序或去掉软件恢复路径。

Wasmi 固定 2.0.0；不启用 WASI、宿主导入、start 函数和多内存。
每次调用创建独立实例，fuel=50,000，递归深度最多 32，线性内存最多 128 KiB / 1 个，表为 0。
先验证模块、ABI 与探测输入，再发布 `Arc<HotGeneration>`。旧读者保留旧 Arc，调用结束后回收；
真实输入触发 trap、越权 mask 或预算耗尽时撤回当前代并隔离失败发布。过时代的失败报告不能撤回新代。
这不是任意原生 DLL 热卸载，也不包含驱动或有副作用插件的状态迁移。

引入 Wasmi 的理由是将可下载代码限制在有验证器和执行预算的 VM 内，自造字节码安全边界不合适。
它只用于控制面的编码器选择；`wat` 仅为开发依赖，文本编译器不进入客户端。
加密复用 `ring`，版本契约使用 `semver`，系统原子替换使用 Windows API。

## 磁盘与恢复

```text
受管理安装的 .neardesk-update/downloads/（旧安装为 Config::path("updates")）
  owner.lock                         OS 独占写租约，进程退出自动释放
  poll.lock / poll.json               同配置目录进程共享检查时刻与网络检查租约
  runtime-<pid>.json                  进程实际装载代际的诊断回执，须与存活 PID 核对
  objects/<sha256>[.part]             按内容复用；HTTP 范围续传；完整对象重新验哈希
  releases/<sequence>-<digest>/       每组件独立文件树 + 已签名 manifest.json
  seen.json / staged.json             最高见过的发布 / 完整下载的发布
  pending.json / active.json          激活事务 / 已选择的代
  previous.json / rejected.json       回退目标 / 已隔离的失败发布
```

所有组件校验成功才推进 staged；实际准备成功才开始激活。磁盘指针使用写临时文件、同步、原子替换。
启动时恢复未确认事务，晚期运行失败也先写恢复日志再撤回指针。再次回退不会把旧版本恢复成它自身。
启动后 2 秒首查，之后每 10 秒检查，失败 60 秒重试；同配置目录内进程去重检查。HTTP 连接复用，
ETag 缓存只接受已验签清单，304 仍检查签名有效期。共享同一配置目录的进程每 5 秒同步本地代际；已完整下载的兼容插件可在无网络时由用户点击激活，仍检查首次激活有效期。
关闭自动更新后不发自动网络请求，已生效组件继续运行；手动检查仍可用。

## 宿主换装与操作协调

纳管目录使用 SYSTEM / 管理员写、普通用户只读权限。服务进程下载、变更指针，其他进程只读同步；
用户点击通过现有鉴权 IPC 携带所见版本摘要提交，防止界面看到 A、后台却换装 B。

`ActivityGate` 在 Windows 使用文件共享模式实现跨进程活动守卫：主控 Session、被控 Connection
和同步轮次持有共享守卫；helper 取得独占守卫后才停止目标安装。所有活动结束后，持久事务仍阻止
新任务进入 `Applying` / `AwaitingHealth`。首次登记的 `bootstrap-pending` 也阻止未验证安装接收新任务。

`.neardesk-update/` 保存 `managed.json`、`host.json`、独立 `host-helper.exe`、`request.json`、
恢复任务配置和启动挑战/回执。宿主顺序为：验证已安装签名基线 → 校验完整候选和完整备份 →
Prepared → 停止精确路径的目标进程 → Applying → AwaitingHealth → 启动匹配编译版本、加载匹配
DLL 的服务并观察至少 5 秒持续心跳 → Committed。健康回执来自 IPC 与服务装配完成，不代表
Flutter 首帧或公网可达性已验证。独立计划任务在中断后恢复，活动锁由 OS 在进程死亡时释放。

主动回退保留已下载版本，允许再次点击更新；故障回退隔离失败发布。恢复前先验证所有备份，
最低安全版本阻止回到已被淘汰的宿主版本。不能让普通插件修改安全下限、签名根或恢复目录。

HTTP 对象请求每块最多 256 KiB、每次最长 10 秒；校验 Content-Range、总长和最终 SHA-256。
活动期间限速 64 KiB/s，空闲时 2 MiB/s。后台下载不要求断开会话；用户操作可打断当前下载，
重试从已保存的部分继续。大对象服务器必须支持标准 HTTP Range，发布工具会实测此能力。

## 当前验证与剩余边界

- 已实现签名静态发布、客户端显式更新/回退、代码策略热切换和 Windows 宿主事务/协调代码。
- 开发构建不默认请求未经验证的服务器。`NEARDESK_UPDATE_BASE_URL` 指定已验证静态根，
  `NEARDESK_RELEASE_VERSION` 记录该完整构建的版本；上游协议版本保持独立。显式配置可覆盖地址，信任根不变。
- 首次安装需要一次两端空闲的管理员操作；安装脚本默认为只读计划。首次覆盖旧包期间的断电恢复
  尚无完整自动事务保证，备份及清单保留供恢复；不能把后续宿主事务保证扩大到首次迁移。
- 尚未部署正式静态入口、纳管两端、运行真实宿主升级/回退或远控会话不停机热切换验收。
- 尚未实现磁盘配额/缓存清理、任意原生 DLL 热卸载或通用有副作用插件迁移。

`工具/update-server/test-core.cmd` 运行独立 Windows 核心与 helper 测试，`test-client.cmd` 运行
真实回环 HTTP 客户端用例。发布/接收与跨语言 Wasm 联调在同目录；最新结果记录在任务24和
验证 JSON 中。核心测试、模拟 HTTP 和本地打包均不能替代已安装客户端的端到端验收。
