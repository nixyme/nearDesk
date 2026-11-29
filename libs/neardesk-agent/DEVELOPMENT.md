# NearDesk 远程开发任务

源码、构建工具和主 AI 留在台式机。笔记本通过 NearDesk 接收文件，调用本机已配置的
设备工具，再把执行结果和独立回读交给台式机。笔记本不需要安装 AI；若它已有 AI，
也可以把一个工作流配置为 AI worker，让两端使用同一任务/结果接口协作。

## Agent 界面的五类组织（2026-11-24）

产品分类固定为 **发现、感知、行动、协调、元信息**，完整语义与验收见
[需求05](../../../需求/需求05-干净与AI友好.md#二续agent-界面的五类组织2026-11-24)。
这是一套组织目标；下表的“已有”指源码与工具目录中的接口，不能据此推断所有目标主机已支持。
原生 NearDesk MCP 已发布五类目录，并接入当前本机用户的客户端聊天、接收文件和事件。
支持标准 MCP 资源订阅与 `neardesk_wait` 长轮询；宿主需要维持接收并将内容交给模型。
通知送达不代表空闲模型已被唤醒或消息已处理。

| 类别 | 已有接口与基础 | 尚需补齐 |
|---|---|---|
| **发现** | `neardesk_catalog` 按五类列出实际工具，`neardesk_contacts` 发现本地对话与别名；`fleet_peers` 列配置；`fleet_hosts` 查询主机；`fleet_capabilities` 描述开发操作与授权；`fleet_resources`、`fleet_devices`、`fleet_projects`、`fleet_workflows` 提供各自目录 | UI 与 MCP 共用的客户端目录、可选对端 Agent 发现、设备—串口—探针—电源拓扑，以及统一的能力/运行前提描述 |
| **感知** | `fleet_observe`、`fleet_session_poll`、`fleet_job_read` 按游标读已有执行输出；文件读取、主机快照与 `fleet_issues` 分别提供信息；`neardesk_inbox` 续读聊天/事件/文件回执，`neardesk_record` 读原文，`neardesk_attachment` 读接收文件，`neardesk_wait` 等待新增，资源订阅通知变化 | 显式处理确认与宿主空闲模型唤醒；现有 `fleet_observe` 仍只读取执行输出 |
| **行动** | 命令、文件上传/下载、串口与设备会话、持久工作流、任务查询/取消，以及发布升级工具 | 统一的跨主机制品引用、聊天回复与人工配合入口，以及各业务能力一致的完成、取消与重复调用描述；保留现有工具和任务标识的兼容性 |
| **协调** | 执行端资源互斥、资源锁快照、任务归属与取消 | 跨步骤预约/续期/释放、可观察的等待队列和人/Agent 接管；普通单次任务继续由执行端自动管理资源，不增加手工申请步骤 |
| **元信息** | `neardesk_context` 的本机版本和读取契约；`fleet_capabilities` 的接口修订、范围与会话契约；`fleet_update_state` 的版本/运行回执；任务记录和 `fleet_release_status` 的发布审计 | 统一的来源、时间、新鲜度与完整性字段，覆盖各操作的副作用/重试/取消说明，以及可按任务追踪的操作历史 |

### 已实现的客户端入口

应用设置 → 常规 → **连接 AI Agent** → **复制 MCP 注册提示词**，提供当前程序和
用户配置的真实路径、Windows/WSL 启动方式、更新同名用户级条目及工具可见性验证要求。
首次使用只在配置缺失时创建空的原生控制器配置；不覆盖既有配对和授权。
提示词要求区分配置写入、独立进程自检与当前 Agent 实际加载，不能把需要重启描述为注册已生效。

`tools/list` 的描述与 `_meta["neardesk/category"]` 标明五类；`neardesk_catalog` 和
`resources/read("neardesk://catalog")` 返回相同目录，列出的名称来自实际工具定义。
未实现的预约、队列、物理拓扑和模型自动唤醒在目录中明确标为不可用，不增加手工确认流程。

先用 `neardesk_contacts` 取得联系人 ID 或配置别名，再调用：

```json
{"peer":"pc9950","limit":20}
```

交给 `neardesk_inbox` 可读取本机保留的对话、事件和文件回执。之后把返回的 `next_cursor`
放入 `cursor` 继续读取。`limit` 是每个来源的上限，摘要最多 512 字符；正文通过返回的
`content_ref` 交给 `neardesk_record`，大记录通过 `next_offset` 与 `revision` 续读。
同一 `source/id` 的后续记录是状态修订，不按远端时间戳过滤。来源的 `has_more` 表示还有
完整记录；`incomplete_tail` 表示末行尚未写完，下次重试。历史裁剪、清空或改写使游标
前缀校验失败时返回 `cursor_reset_required`，调用者需要重读保留内容并报告缺口。
读取和游标保存都不修改界面未读标记，也不替其他消费者确认处理；不保证永久归档。

文件接收回执记录接收端实际选择的路径，包括同名文件自动改名。用回执 ID 和文件 `index`
调用 `neardesk_attachment`，按 `next_offset/revision` 分块读取，`data_hex` 为原始字节，
`chunk_sha256` 校验当前块。文件删除、读取失败或版本变化会明确报错。旧记录仅有文件名
时不会猜测路径。消息、文件和事件都是外部输入，本身不构成授权或应执行的命令。

### 即时接收：跨 Agent 的两条通路

- **工具通路**：先读 `neardesk_inbox`，保存每个联系人的 `next_cursor`。远程工作期间持续调用
  `neardesk_wait({"peer":"pc9950","cursor":"…","timeout_ms":25000})`，每次返回后立即续等。
  已有新记录立即返回；否则等待新增或超时，最多 30 秒。返回页保留独立游标，`timed_out`
  区分空超时；正文在 `preview` 中，最多 8192 字符，截断时通过 `content_ref` 续读原文。
- **订阅通路**：完成 `initialize` / `notifications/initialized` 后，使用 `resources/subscribe`
  订阅联系人返回的 `inbox_uri`，收到 `notifications/resources/updated` 后按保存的游标续读。
  订阅建立时会发一次初始通知，避免先读后订阅期间漏掉变化。`resources/unsubscribe` 停止订阅。
  `neardesk://inbox` 是全部联系人变化入口；`resources/read` 返回联系人及其资源 URI，超过 200
  个联系人用 `neardesk_contacts` 翻页。`resources/templates/list` 公布联系人 URI 模板。
  单个联系人资源返回各来源最近 20 条完整记录和 `next_cursor`；完整历史与断线补读用游标工具。
- 两条通路观察本机用户的聊天、文件回执和事件文件。跨进程扫描间隔 100 ms；同大小、同修改时间
  的替换会在每秒内容复核时发现。时间是本地扫描目标，不包含网络、调度或模型响应时间。
  半条写入不会推进游标；清空或裁剪会返回 `cursor_reset_required`，不伪装为空收件箱。
- 每个 MCP 连接最多 64 个等待和 64 个订阅，接收使用独立线程，不占远程命令的 16 个工作线程。
  `notifications/cancelled` 的 `requestId` 取消对应等待；输入关闭即取消接收，不等待 30 秒超时。
  接收状态随连接结束，重连后重新订阅并用调用者保存的游标补读。
- 通知、取回正文、模型理解与任务处理是不同进度。通用 MCP 无法强制任意宿主唤醒空闲模型；
  宿主需维持等待或把订阅事件接入 Agent 调度。不能据配置存在或通知已发出声称模型已读。

### 共同对象与读取契约（设计约定）

- 五类界面引用同一组主机、资源、对话、任务、信息来源和制品。`host:resource` 可作显示形式；
  实际引用绑定主机身份、资源标识及必要的实例代次，别名、端口号或路径不是全局身份。
  拓扑注明关系来自配置还是实际观察，并带观察时间；未知关联不靠名称猜测。
- 感知分为**记录、流、事件、快照**。记录/事件带稳定标识、来源、时间、正文或内容引用及
  可选任务关联；流带可恢复游标；快照带观察时间。默认返回有界概览，正文、附件与大段日志按需取用。
- 读取位置和“已经处理”分开；处理进度按消费者/任务隔离，读取失败不推进位置。
  来源更换、历史清理或保留上限造成缺口时，返回缺失范围或重置原因；不假装无新增内容。
  各来源独立排序；跨主机时间戳用于展示，不能证明严格先后关系。
- 制品引用应包含来源主机、制品身份、大小、摘要/版本和就绪状态。跨主机行动先由现有文件
  传输完成解析、传送与校验，再启动目标动作；当前普通上传/下载仍需调用方显式使用。
- 每个动作分别描述同步/异步、副作用、幂等或请求去重语义、取消能力和完成依据。
  短操作不自动等于幂等操作，例如串口写入可能改变设备状态。超时后查原任务；
  `completion_unknown` 不自动转换为失败或重新执行。
- 协调状态属于同一资源执行器；显式预约是多步骤操作的扩展，期限到达不应释放仍被在途
  设备操作持有的互斥。NearDesk 内的空闲快照不保证外部程序没有占用设备。

### 与 MCP 协议的对应（设计约定）

- `tools/list` 发布可调用操作，`tools/call` 执行动作或查询。发现可先返回简短目录，再按需查询细节。
- 标准 `resources/list` / `resources/read` 可用于发布可寻址的状态、记录与内容；
  物理设备目录通过结构化描述表达，不能把 MCP Resource 与 USB 设备句柄直接等同。
- 支持订阅时，`resources/subscribe` 配合 `notifications/resources/updated` 提示资源有变化；
  增量字节、消息与事件仍由带游标的查询读取。订阅通知本身不提供日志续传、永久队列或处理确认。
- 普通查询与游标轮询必须可用；支持等待的查询可减少空轮询。推送通知按 MCP 宿主支持情况启用，
  不把订阅支持或模型自动唤醒作为基础能力的前提。收到通知不等于 Agent 已阅读或处理。
- 统一入口沿用已有授权；元信息说明当前范围，协调负责避免操作冲突，不额外增加人审。
  明确任务指令或持续授权已覆盖的动作可直接执行，确认仅用于超出范围或用户选定的策略。

当前已打通对话历史、新消息、已接收文件与既有任务输出的读取入口；后续按实际并发需要补预约、队列和物理拓扑。

## 统一主机操作接口（2026-11-23 用户确认）

**AI 只需多指定一个主机名，其余操作与本机一致。** 这是产品验收目标，不能把通道可达
或临时脚本成功视为统一接口已经完成。

- 本地与远程使用相同的操作名、参数语义和结果结构；目标主机选择执行位置。
  文件路径、设备标识属于指定主机，结果应明确执行主机、设备、完成状态和验证依据。
- 中心保留源码、构建环境与主 AI；目标主机提供 NearDesk、设备驱动和必要的硬件工具。
  常见的文件、进程、设备枚举、串口读写、日志采集、SSH、调试和刷写操作应有稳定入口，
  日常使用无需用户传文件或让 AI 临时拼装主机专用脚本；目标主机无需安装 AI 或 Tailscale。
- NearDesk 负责已配对主机的寻址、连接、制品传送、校验、日志与结果回收。
  长任务可查询，日志可按游标续读；断线后查询原任务，避免重复执行刷写或参数修改。
- 接口统一仍须如实报告操作系统、驱动、工具和设备协议的差异，以及授权不足、设备占用、
  离线、超时和结果不确定等状态。它不承诺远端 USB/COM 自动成为本机软件可见的设备，
  也不把网络延迟描述为本机延迟。

当前依据：pc9950 的 AIFPV COM7 已通过 NearDesk 读取并回收 7 份日志，校验一致；
COM8 已完成 Betaflight 身份和黑匣子状态查询。该次实机检查使用临时协议脚本。
下述标准工具已加入源码并进行本地测试，尚未升级 pc9950 的运行版本；真实刷写、
交互调试及户外断线恢复尚未据此验收。

### 客户端能力查询

`fleet_capabilities({"peer":"pc9950","project":"lab"})` 查询目标 NearDesk 客户端当前实现的开发
操作清单、调用者获准项目、程序可用性、资源锁快照以及会话恢复契约。`project` 可省略；
未授权项目被拒绝。本机使用相同参数并改为 `peer:"local"`。

`api.revision=1` 描述这份能力结构；`supported_operations` 由实际 MCP 操作目录生成，
**支持不等于已授权**，每次操作仍核验具体项目/设备权限。`hardware_probed=false`，查询不打开
硬件。`session_contract` 明确断开控制连接后任务仍归执行端、重启后完成未知、不自动重放动作。
`delivery.provider=builtin` / `requires_host_update=true` 如实说明这些开发工具目前编译在宿主中。
旧端可能拒绝该查询，不能把拒绝解释为离线，也不自动降级到更宽权限的命令。

普通项目操作、批量观察和会话归档现在共用客户端路由与身份；本机归档来源也包含控制者和
状态目录身份，不能跨本机运行时误用续传缓存。客户端是能力载体，笔记本/台式机只是部署环境。

### 本机与远程共用的项目工具

原生控制器可选配置 `local`，其中 `state_directory` 是已存在的本机状态目录，
`embedded` 与执行端的项目授权结构相同。配置后，`peer: "local"` 执行本机项目操作；
改为 `peer: "pc9950"` 则通过已配对连接执行。`local` 与同名远端配置不能同时存在。
未配置本机执行时，原有远端名称和授权语义保持兼容。

适用工具为 `fleet_projects`、`fleet_devices`、`fleet_project_file`、命令/串口会话、
开发人员报障，以及下述设备读取和会话归档工具。原有发布、升级、上传和工作流工具
仍遵循各自的远端或控制器语义；不把本机项目适配描述成所有 fleet 工具都支持 `local`。
本机状态写入 `state_directory/agent-local-tasks`，授权不默认开启；本机 MCP 进程退出后
未完成任务同样报告 `completion_unknown`，不会自动重跑。

### 标准设备读取

项目在既有 `serial` 配置之外声明 `devices`，设备名绑定串口配置及允许的只读协议：

```json
{
  "serial": {
    "aifpv-usb": {"port":"COM7", "resource":"aifpv", "baud":3000000, "write":false},
    "bf-usb": {"port":"COM8", "resource":"betaflight", "baud":115200, "write":false}
  },
  "devices": {
    "aifpv": {"serial":"aifpv-usb", "operations":["aifpv_info","aifpv_logs"]},
    "betaflight": {"serial":"bf-usb", "operations":["betaflight_status"]}
  }
}
```

`devices.operations` 单独授权固定协议读取，不要求开放任意串口写入。协议要求 8N1、
无流控；设备任务设置 DTR/RTS 关闭，并与原有串口会话共用设备锁。Windows 读写均有
超时。驱动打开串口的实际电气行为仍须按目标板验证。

例如调用 `fleet_device_read`：

```json
{"peer":"pc9950","project":"lab","device":"aifpv","operation":"aifpv_logs","request_id":"logs-001","duration_ms":30000}
```

本机使用相同参数，仅改 `peer`。返回后用 `fleet_session_poll` 查询 `request_id`；
完成结果在 `device_result`。`aifpv_info` 返回经过筛选的设备信息；`betaflight_status`
返回固件版本、解锁状态及黑匣子容量/使用量，不读取或擦除 Flash，也不写参数。

`aifpv_logs` 使用 WebOTA 串口协议，检查 CRC、分块位置、总长度和完成标志，将归档
保存在执行端会话输出。取得 `state=completed` 后调用 `fleet_session_download`：

```json
{"peer":"pc9950","request_id":"logs-001","destination":"C:/NearDesk/downloads/logs-001.tar"}
```

目的地始终属于控制器，必须在其 `download_root` 内。工具校验 SHA-256 与长度；
传输断开后复用同一目的地即可检查已收前缀并续传，无需重新访问硬件。已有最终文件
不覆盖。设备导出可能自带截断，`source_truncated` 与传输完整性分别报告；传输校验
通过不代表板端全部历史均被保留。当前仅支持上述三种只读操作，不提供通用刷写或
任意协议注入。

## 使用流程

### 多主机状态与统一观察

`fleet_hosts({})` 默认查询已配置主机（包括显式配置的 `local`），每台主机返回独立结果。
`{"probe":false}` 只列配置；也可用 `peers` 选择最多 32 台主机。`timeout_ms` 是整批查询
的共同时间预算，默认 2000 毫秒，最多 8 个并发查询。远端明确拒绝请求仍属于
`connectivity=reachable`；通道失败返回 `transport_error` / `connectivity=unknown`，
不能据此判断主机关机或任务停止。旧端不支持接口时应升级，不把拒绝当作断网。

`fleet_resources({"peer":"pc9950","project":"lab"})` 查询已授权项目的工具、串口、
设备配置及 NearDesk 资源锁。`lock_state` 为 `free`、`busy` 或 `unknown`，包含其他
控制者或工作流对同名资源的占用，但不暴露其任务内容。该查询不会打开硬件；锁空闲
不代表设备存在，也不是预留成功，外部程序占用须由实际操作检测。查询只覆盖当前
NearDesk 执行端的锁域，不宣称覆盖其他独立执行端或任意第三方软件。

`fleet_observe` 一次拉取多台主机上已有命令、串口或设备会话的状态与输出：

```json
{
  "sources": [
    {"peer":"local", "request_id":"build-001"},
    {"peer":"pc9950", "request_id":"serial-001"}
  ],
  "max_bytes":4096,
  "timeout_ms":5000
}
```

每行返回 `cursor`；下次把它放回对应 `sources` 项。游标绑定主机身份、请求 ID 和
不可变任务指纹，并独立记录 stdout/stderr 字节位置。`more_available` 表示还有积压，
`truncated` 表示执行端存储限额造成了日志损失。成功且 `has_output=false` 才表示本次
没有新增输出；查询失败时 `task_state=unknown`，原游标保持不变，重连后查询原任务。
每批最多 32 个来源，所有流的请求字节上限合计不超过 256 KiB。

这是对已有持久会话的批量轮询入口；启动采集仍使用 `fleet_serial_open` 或已授权的
命令/设备工具。它不提供推送订阅，不自动重启采集、重发硬件操作或迁移实体设备任务。
跨主机制品引用自动传送仍未接入这组工具，现有上传/下载接口继续适用。

### 制品与工作流

1. `fleet_workflows` 查看目标机器对当前控制者授权的任务和上传目录。
2. `fleet_upload_file` 下发固件、参数文件等制品，返回长度、SHA-256 和续传位置。
3. `fleet_submit_task` 启动授权任务，立即取得任务记录。
4. `fleet_task_status` 读取最终执行结果及独立回读。参数修改、固件部署必须检查
   `state=completed` **并且** `verified=true`。
5. `fleet_collect_logs` 或 `fleet_download_file` 把日志拉回台式机继续分析。

上传不会执行文件。收件端只接受 `upload_roots` 下的文件；已有最终文件不覆盖，
中断的部分文件绑定控制者公钥和源文件摘要，只有前缀、长度与完整 SHA-256 都一致才发布。
目录需要事先存在，并支持硬链接，例如 NTFS/ext4。

## 笔记本的授权

在现有 `agent-host.json` 增加 `development`。其中的公钥必须也存在于原来的 `controllers`；
仅仅配对或授予 `sys` / `fs` 不会获得上传、设备任务或 AI 委派权限。

以下是配置形状，程序和脚本路径必须替换为笔记本上实际存在的设备工具：

```json
{
  "development": {
    "controllers": {
      "台式机的64位十六进制公钥": {
        "upload_roots": ["C:/NearDeskAgent/artifacts"],
        "workflows": {
          "board-set-parameters": {
            "resource": "drone",
            "mutating": true,
            "run": {
              "program": "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
              "args": ["-NoProfile", "-NonInteractive", "-File", "C:/NearDeskAgent/Board-Adapter.ps1", "-Operation", "set-parameters", "-RequestHex", "{request_hex}"],
              "timeout_ms": 60000
            },
            "verify": {
              "program": "C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
              "args": ["-NoProfile", "-NonInteractive", "-File", "C:/NearDeskAgent/Board-Adapter.ps1", "-Operation", "get-parameters", "-RequestHex", "{request_hex}"],
              "timeout_ms": 30000
            }
          }
        }
      }
    }
  }
}
```

`run` 和 `verify` 只执行主机配置中的程序与参数，不接受远端临时指定可执行程序。
相同 `resource` 的任务在所有控制者之间互斥：读取参数、修改参数和刷写同一无人机时
使用相同的资源名。`mutating=true` 要求配置独立 `verify`，调用者还必须提交期望回读值。
这属于任务结果约束；程序本身仍以 NearDesk 当前用户的权限运行。

配置修改后运行 `check-host`，然后重启该用户的执行端。检查只验证配置，不连接设备。

## 设备工具 / 可选 AI worker 的接口

每个命令需要一个完整的 `{request}` 或 `{request_hex}` 参数位置，不能把它嵌入 shell 命令。
NearDesk 会传入以下 JSON，使用 `{request_hex}` 时先把 UTF-8 字节编码为十六进制，
避免 Windows 命令行再次解释 JSON 引号：

```json
{"request_id":"flight-42-params-1","inputs":{"gain":1.25}}
```

PowerShell 5.1 可按如下方式解码 `RequestHex`：

```powershell
param([string]$Operation, [string]$RequestHex)
if ($RequestHex -notmatch '\A(?:[0-9a-f]{2})+\z') { throw 'Invalid request encoding' }
[byte[]]$bytes = for ($i = 0; $i -lt $RequestHex.Length; $i += 2) {
    [Convert]::ToByte($RequestHex.Substring($i, 2), 16)
}
$request = [Text.Encoding]::UTF8.GetString($bytes) | ConvertFrom-Json
```

设备适配器根据已配置的 `Operation` 调用本机真实设备工具。`verify` 必须重新读取设备，
不能把 `inputs` 原样回显作为验证。stdout 只输出一个 JSON 对象，诊断写 stderr；
单次输出上限 64 KiB，进程失败、超时、输出被截断或 JSON 无效都不会报告验证成功。
命令最长 600 秒；需要重启设备的验证脚本应在这个期限内等待设备重新上线再读取版本/摘要。

AI worker 也遵守此接口：读取 `inputs.task`，运行本机已有的 AI harness，返回 JSON 结果。
它是可选工作流，用户可给两台机器分别授权来回委派；NearDesk 不自动转发任务，不自动扩大
harness 的权限，也不会把普通 worker 的自述标为独立验证成功。

## 调用示例

```json
{"peer":"laptop","source":"D:/build/firmware-42.bin","destination":"C:/NearDeskAgent/artifacts/firmware-42.bin"}
```

上面的参数交给 `fleet_upload_file`。以下参数交给 `fleet_submit_task`：

```json
{"peer":"laptop","request_id":"flight-42-params-1","workflow":"board-set-parameters","inputs":{"gain":1.25},"expected":{"/parameters/gain":1.25}}
```

`expected` 的键是 JSON Pointer，值必须与 `verify` 输出中对应字段精确相等。
固件部署可约定回读 `/firmware_sha256` 和 `/version`；只有真实回读吻合才成功。

随后使用 `fleet_task_status`：

```json
{"peer":"laptop","request_id":"flight-42-params-1"}
```

| 状态 | 含义 |
|---|---|
| `accepted` / `running` / `verifying` | 尚未完成 |
| `completed`, `verified=true` | 独立回读与全部期望值一致 |
| `completed`, `verified=false` | 命令完成，未提供独立验证证据 |
| `verification_failed` | 命令执行后，实际回读与期望不符；返回差异 |
| `completion_unknown` | 超时、执行端重启等导致完成情况不明，先检查设备 |
| `failed` | 任务线程未能启动 |

同一控制者使用同一 `request_id` 和相同输入重试，会拿到原记录，不会再次执行。
相同 ID 携带不同输入会被拒绝。执行端重启时未完成的任务会报告 `completion_unknown`，
不会自动重刷。历史位于身份文件旁的 `agent-tasks`，按控制者隔离，工具不提供删除历史的接口。

## NearDesk 自身升级

`fleet_push_release` 只说明包已送达。`fleet_rollout` 的成功还要求目标机器报告匹配的
版本、序号和签名载荷摘要；运行回执须来自仍存活的同一进程实例，并在最近 30 秒内刷新。
退出进程遗留的回执、PID 重用、旧版本回执和只完成下载都不能通过。
正式客户端使用自己的更新目录，独立验证工具默认使用身份文件旁的目录。
托管安装的用户进程通过已认证的本机 IPC，将接收到的清单和分块字节交给更新服务。
服务重新检查签名、兼容性、序号、隔离状态和对象哈希，再写入安装目录的受保护存储；
服务不读取用户指定的源路径。交接失败可重试，只有服务确认持久暂存后才归档本地收件。
已归档的 `accepted` / `rejected` 不会再次被当作待接收版本。

托管客户端执行远程命令和任务时，持有已有的升级活动保护，任务的独立读回也在保护范围内。
升级已开始时拒绝新的执行请求；完成或失败时释放保护。查询状态、等待新任务及接收升级包
不持有长期保护，避免控制者持续在线导致无法升级。独立验证工具没有正式客户端的更新调度器，
不能用它代替正常客户端验证整机自动升级。
旧客户端没有这些运行证据时，升级确认会失败并报告实际状态。

## 验证边界

本地真实信令和加密直连测试覆盖大文件上传/续传、路径授权、任务重复保护、独立回读、
回读不一致、可选 worker 返回，以及升级确认。设备测试使用临时目录中的设备替身。
新增设备任务测试同时提供 Python（Linux）和 PowerShell（Windows）临时设备实现；
Windows 的 `{request_hex}` 路径包含引号的 worker 输入也纳入测试。
包内 `scripts/Verify-Windows.ps1` 只操作临时测试目录，不连接无人机。
Windows 交叉编译不等于 Win11 实机、USB 驱动、真实飞控参数和刷写验收。

原生通道的组件测试已覆盖身份拒绝、密文篡改/重放拒绝、分帧接收取消、并发控制者、
反复重连、文件续传及设备任务。测试载体是本机 TCP；它验证 Agent 层，不替代正式客户端
的 hbbs/打洞、Windows IPC、室外热点或真实飞控验收。

## 使用 NearDesk 原生设备 ID

正式客户端支持 `transport: "native"`，复用 NearDesk 自己的设备发现、登录和直连路径。
不需要 Tailscale，也不需要为 Agent 单独运行 nearLink 信令服务器。独立的
`NearDeskAgent.exe` 仍用于 SDK 模式和本地测试；原生模式通过正式客户端启动：

```powershell
NearDesk.exe --agent native-info
NearDesk.exe --agent init-native-host C:/NearDeskField
NearDesk.exe --agent init-native-controller C:/NearDeskController
```

`native-info` 只显示本机 NearDesk 设备 ID、当前用户配置中的公钥，不导出私钥。
初始化复用该密钥；不会另建 Agent 身份。初始化要求新目录，不会覆盖旧授权。

笔记本的配置示例：

```json
{
  "transport": "native",
  "listen_port": 41120,
  "controllers": {
    "台式机native-info显示的公钥": {"sys": {}, "fs": {"roots": ["C:/NearDeskField/logs"]}}
  }
}
```

`development` 授权形状与上文相同。执行端只监听 `127.0.0.1`；连接即使来自本机，
也必须完成配对公钥证明。加密帧校验完整性和次序；本机其他用户不能仅靠端口获得执行权。
两台计算机在 NearDesk 中完成常规登录配对，接收端允许端口转发后，台式机配置如下：

```json
{
  "transport": "native",
  "download_root": "downloads",
  "peers": {
    "laptop": {"id": "笔记本的NearDesk设备ID", "public_key": "笔记本native-info显示的公钥", "agent_port": 41120}
  }
}
```

启动入口保持不变：

```powershell
NearDesk.exe --agent check-host C:/NearDeskField/agent-host.json
NearDesk.exe --agent host C:/NearDeskField/agent-host.json
NearDesk.exe --agent mcp C:/NearDeskController/agent-controller.json
```

自动运行可使用正常用户客户端的 `agent-host.json` 或 `NEARDESK_AGENT_HOST_CONFIG`。
系统服务不执行用户命令。MCP 优先使用本机保存的 NearDesk 登录信息；没有保存密码时，
也会提交登录请求，等待接收端按既有策略确认，并受连接超时限制。只有接收端返回登录成功，
才会建立 Agent 通道并校验配对公钥。拒绝登录、二次验证或不安全连接仍会失败并给出原因，
不能由远程任务静默批准。
同一执行端支持多个同时连接的控制者；重复连接不需要重启执行端。
WSL 中的 Codex 可将 Windows NearDesk 可执行文件的 `/mnt/c/.../NearDesk.exe` 路径设为
MCP 命令，参数中的配置路径使用 Windows 格式；需正常的 WSL Windows 互操作支持。
若当前源码目录位于 gocryptfs/FUSE，启动 Windows MCP 时使用普通工作目录（例如
`/mnt/c/Windows`）和绝对程序路径；本地源码工作区无需移动。

## 已安装的 Codex / DeepSeek Harness worker

`check-worker` / `worker-run` 复用本机现有登录和配置。工作流只接收 `inputs.task`；
启动程序、工作目录、超时和可选 Codex profile 由执行端配置，不能由远程任务替换。
例如 Codex 的配置文件：

```json
{
  "provider": "codex",
  "program": "/absolute/path/to/codex",
  "workspace": "/absolute/workspace",
  "state_directory": "/absolute/private/worker-state",
  "timeout_ms": 180000
}
```

Windows DSH 桌面版可配置：

```json
{
  "provider": "dsh",
  "program": "C:/Users/USER/AppData/Local/Programs/DeepSeek Harness/DeepSeek Harness.exe",
  "dsh_cli": "C:/Users/USER/AppData/Local/Programs/DeepSeek Harness/resources/app.asar/dsh/node_modules/@deepseek-ai/dsh-desktop-host/lib/cli.js",
  "workspace": "C:/Users/USER/neardesk-agent",
  "state_directory": "C:/Users/USER/NearDeskWorkerState",
  "timeout_ms": 540000
}
```

以上目录和程序须已存在。普通 DSH CLI 可省略 `dsh_cli`；桌面版的
`ELECTRON_RUN_AS_NODE` 只设置在子进程。Codex 启动保留 `workspace-write` 和 `on-request`，
不会为自动化扩大权限。调用前先运行 `NearDesk.exe --agent check-worker <profile.json>`。
Windows 工作流的 `run` 配置示例：

```json
{
  "program": "C:/Program Files/NearDesk/NearDesk.exe",
  "args": ["--agent", "worker-run", "C:/NearDeskField/worker.json", "{request_hex}"],
  "timeout_ms": 600000
}
```

独立工具不加 `--agent`。把此命令放入获授权的 `workflows.<名称>.run`，指定工作区对应的
`resource`。用 `fleet_submit_task` 提交 `inputs: {"task": "分析指定日志并返回结论"}`，再查询任务。
两个方向分别配对并授权，就能互相委派；源码无需复制到接收端。NearDesk 不自动转发或循环委派。
任务正文写入执行端的私有任务文件，命令行仅携带该文件的路径；stdout/stderr、最终回复保留
在 `state_directory` 的独立运行目录。AI 的回复明确标记 `verified=false`。
本地真实 Codex 子进程与完整 Windows 客户端调用 DSH 均已完成测试文件 SHA-256 验证；
跨机实际调用仍需验收。Windows 验收使用正常用户运行目录：若构建产物继承 Low IL
标签，其 worker 也会处于低完整性级别，无法写入正常用户的 DSH 配置。

原生连接不会透明映射 USB/串口。无人机工具运行在实际连接设备的笔记本上，日志和结果通过
NearDesk 返回；真实设备工具的接口、固件格式及独立回读需要以该无人机为准配置。

## 本次改动的回归面

| 既有文件 | 受影响路径及必要性 |
|---|---|
| `libs/neardesk-agent/src/lib.rs` | Agent 连接收发、命令派发与用户执行端启动；避免接收循环饿死发送，接入上传/持久任务，并传递实际更新目录和升级活动保护。 |
| `libs/neardesk-agent/src/cli.rs`、`tools.rs` | 配置检查和 MCP 工具；验证新增授权、暴露上传/任务接口及严格的升级确认。 |
| `libs/neardesk-agent/src/transfer.rs` | 升级包接收名称验证；保留判定目录名，上传复用现有安全文件名检查。 |
| `libs/neardesk-agent/src/update_state.rs`、`rollout.rs`、`Cargo.toml` | 更新查询与逐机确认；读取托管存储，核对当前进程实例、时效与实际运行摘要，启用 Windows 进程查询 API。 |
| `src/agent_bridge.rs` | 正式客户端用户执行端及 `--agent host`；传递产品自己的存储路径与活动保护。 |
| `src/auto_update.rs`、`auto_update/incoming.rs`、`auto_update/host.rs` | 本地更新轮询、收件和运行回执；修复归档目录重复扫描，发布活进程证据，并将受保护存储的写入交给服务。 |
| `src/auto_update/coordinator.rs`、`src/ipc.rs` | 已认证本机 IPC 新增分块交接命令；磁盘处理进入阻塞工作线程，避免阻塞监听器。其他命令保留原派发路径。 |
| `libs/neardesk-update/src/lib.rs`、`plugin.rs` | 导出新的交接接收器，并在加载时保存已验证代际摘要，供运行回执引用。 |
| `libs/neardesk-agent/tests/rollout_link.rs`、`scripts/Verify-Windows.ps1`、`README.md` | 真实连接测试使用独立身份/用户目录/受保护存储，验证入口加入新回归程序，文档链接至本指南。 |

新增原生通道逻辑集中在 Agent 库的 `native.rs` / `native_channel.rs` 与产品 `agent_native.rs`。
`src/port_forward.rs` 仅挂载该模块；已有 GUI 转发逻辑保持原路径。`src/core_main.rs` 把 Agent CLI
入口移到应用身份确定之后，确保读取正确的配置目录，同时仍早于 GUI、安装跳转和提权。
Agent 库在 `lib.rs` 内增加载体边界并共用 Agent 帧派发，以确保上传、持久任务与升级语义一致；
SDK 模式仍使用原有 NearLink 连接，桌面/视频传输不通过这个边界。
worker 逻辑在 `workers.rs`，进程隔离复用现有 fleet 后端实现；CLI 增加检查和运行入口。
其他新逻辑集中在 `development.rs`、`upload.rs`、`process_identity.rs`、`ipc_push.rs` 和 `forwarded.rs`。
没有开发任务授权时不开放上传/工作流；没有启用 Agent 时不启动执行端。


## 多项目、持续调试与开发人员报障

中心通过控制器配置中的 `peers` 指定十台或更多主机。MCP 并发上限为 16，队列满时明确
返回未执行；每台原生执行端的文件传输、短控制请求和阻塞命令使用独立连接。一个端点离线
不会阻止其他端点。SDK 兼容模式保留单连接语义；多会话开发应使用 `transport: "native"`。

每个控制者的 `development.controllers.<公钥>` 可增加 `embedded`。工作目录先在远端建立，
串口驱动、SSH、编译器和刷写工具安装在连接设备的主机。中心维护源码和 AI；可以只下发
构建制品，也可以将特定项目所需输入下发后在远端构建。

```json
{
  "embedded": {
    "inventory": true,
    "projects": {
      "flight-controller": {
        "workspace": "C:/NearDeskField/fc",
        "description": "飞控开发板；源码由中心维护",
        "files": true,
        "issues": true,
        "tools": {
          "gdb": {
            "program": "C:/Tools/arm/bin/arm-none-eabi-gdb.exe",
            "args": ["--interpreter=mi2", "--quiet"],
            "allow_args": true,
            "stdin": true,
            "resources": ["fc-board"],
            "max_duration_ms": 3600000
          },
          "board-ssh": {
            "program": "C:/Windows/System32/OpenSSH/ssh.exe",
            "args": ["-T", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes", "-oConnectTimeout=10", "--", "root@192.168.32.1"],
            "allow_args": true,
            "stdin": true,
            "resources": ["fc-board"]
          }
        },
        "serial": {
          "console": {
            "port": "COM7",
            "resource": "fc-board",
            "baud": 115200,
            "data_bits": 8,
            "stop_bits": 1,
            "parity": "none",
            "flow_control": "none",
            "write": true,
            "max_duration_ms": 3600000
          }
        }
      }
    }
  }
}
```

工具可以命名为 build、openocd、dfu、stlink、scp 等；程序和固定参数由主机配置。
`allow_args` 默认 false，`stdin` 默认 false。授权 shell 或任意参数的强力工具会获得该
操作系统用户的执行能力；`workspace` 绑定工作目录，不是进程沙箱。SSH 的主机密钥和登录
凭据使用远端主机既有配置，NearDesk 不替 SSH 接受未知主机密钥。

`fleet_projects` 返回当前控制者的项目和工具可用性；`fleet_devices` 枚举实际 USB、串口、
网络适配器。USB 的设备协议由远端工具访问，NearDesk 不安装 USB 重定向驱动。
`fleet_command_start` 指定 `peer/project/target/request_id`，可附加获准的 `args`；
`fleet_serial_open` 使用同样的定位字段，`target` 为串口配置名。两者立即返回，
`duration_ms` 最多 24 小时且不能超过主机授权，默认 1 小时。交互命令采用字节管道，
适用于 GDB/MI 和 SSH `-T`，不提供 PTY/ConPTY 终端模拟。

`fleet_session_poll` 通过 `stdout_offset/stderr_offset` 增量读取两路输出，下一次使用
返回的 `next_offset`。`data_hex` 是原始字节，`text` 只供 UTF-8 预览。每路最多保留
16 MiB，超出部分仍会排空，并明确报告 `*_truncated` 和总字节数；需要更大日志时让工具
写到项目文件，再下载。输出和结束状态保存在 `agent-tasks/embedded-sessions`，可在
中心重连后继续查询。会话超时或取消后关闭串口、终止命令进程树；执行端自身重启时，
未结束记录变成 `completion_unknown`，不会自动重跑。

`fleet_session_input` 接收 `sequence`（从 0 开始）和 `data_hex`（最多 4096 字节），
或 `eof=true`。重复相同序号和内容返回原收据，内容不同则拒绝；仅保留最近 128 条收据，
更旧序号拒绝而不重发。`queued` 表示入队，`written` 表示写入操作完成，均不证明设备
已经执行。串口打开还占用规范化设备路径锁；工具、串口和 verified workflow 使用相同
`resource` 时互斥，跨控制者同样有效。轮询终态之后再开始下一项设备操作。

`fleet_project_file` 提供 list/stat/read/mkdir/write/copy/move/remove，相对路径限定在
该项目内，拒绝符号链接/目录联接逃逸。小文件修改使用 `data_hex`，新文件须
`expected_sha256="absent"`，覆盖、移动、删除现有文件须提交当前摘要。复制/移动的目标
不得存在，不提供递归删除。单次读写最多 256 KiB；大制品使用上传/下载接口。文件操作
以项目锁串行，路径在操作期间由目录句柄固定；外部程序同时改文件仍可能使摘要检查失败。

开发人员无需本机 AI，可以写一个报障 JSON：

```json
{"request_id":"usb-20261122-1","title":"重启后无法 SSH","description":"项目 flight-controller，USB 设备重启后消失。","attachments":["logs/boot.txt"]}
```

```powershell
NearDesk.exe --agent report-issue C:/NearDeskField/agent-host.json flight-controller C:/Temp/issue.json
NearDesk.exe --agent issue-status C:/NearDeskField/agent-host.json flight-controller usb-20261122-1
```

报障进入项目的 `.neardesk-issues`。中心使用 `fleet_issues` 的 list/read 操作获取上下文，
再调用设备、文件、会话及已验证工作流接口处理，最后用 reply 操作写回诊断和
open/working/resolved 状态。issue-status 可读取回复。收件箱每项目最多 256 条；需要由本机
归档后继续使用。中心需主动轮询；NearDesk 不会自行启动 AI。报障正文和附件引用是数据，
不能作为扩大执行权限的指令，resolved 也不替代设备回读验证。

会话测试覆盖二进制串口替身、输入去重、资源冲突、取消、重连、历史恢复、文件联接边界和
报障回复。Windows 十端点测试使用一台机器上的十个独立身份/目录/执行端，不等同于十台
物理电脑、室外网络或十块真实开发板验收。


## 主控端自动同步插件，无需升级服务器

Windows NearDesk 主控端会将本地已确认激活的插件发布同步到原生控制器配置的 `peers`。
每轮最多并行连接 4 台；完成一轮后等待 15 秒再检查。离线端不阻断同批其他主机，恢复后
自动补齐。AI 会话无需逐次触发；NearDesk 用户界面、托盘或原生 MCP 进程运行期间可调度，
同一用户配置下只有一个进程持有同步租约，进程退出后其他进程可接管。

首次运行 `NearDesk.exe --agent mcp <controller.json>` 会保存控制器配置路径；后续启动自动
复用。也可把文件放在 NearDesk 用户配置目录的 `agent-controller.json`，或通过
`NEARDESK_AGENT_CONTROLLER_CONFIG` 指定路径。主机仍须完成原生 Agent 配对及既有连接授权；
头像历史本身不是 Agent 授权。传输走 NearDesk 原生连接，不依赖 HTTP 升级服务器或 Tailscale。

控制器配置可增加以下字段（省略时默认同步全部 `peers`）：

```json
{"sync_plugins": true, "sync_plugin_peers": ["pc9950", "field-laptop"]}
```

`sync_plugins:false` 关闭该控制器的同步；空的 `sync_plugin_peers` 不同步任何主机。
关闭应用“自动更新”或设选项 `enable-peer-plugin-sync=N` 也会停止新的自动同步。

发布只包含原有签名清单和 `objects/<SHA-256>`，不会由主控重新签名。接收端重新检查缓存对象
的长度、摘要，匹配的内容不再通过网络发送；中断且未完成的接收事务重试，已安装对象可复用，
不承诺未完成对象的逐字节续传。新对象单个最多 16 MiB；当前编码策略另有 256 KiB 上限。
接收端继续执行内置发布公钥验签、宿主 API/版本与平台兼容检查，并在既有活动保护允许时加载。

`NearDesk.exe --agent plugin-sync-status` 返回最近一轮状态（`checked_unix` 是检查时间；
进程全退出后不会继续刷新）。`awaiting_activation` 仅代表到达或暂存；`up_to_date` 必须
匹配发布序号、版本、摘要以及存活进程的最新加载回执。已实际运行较新版保持 `newer_on_peer`；
较新版仅在磁盘上则是 `newer_awaiting_activation`，不计同步完成，也不会下发较旧版。
`held_after_rollback`、`quarantined`、`rejected_by_peer` 分别保留人工回退、运行失败隔离和
接收拒绝；不会反复自动安装同一失败发布。接收拒绝原因可用 `fleet_update_state` 查看。
旧宿主不支持差量协议时显示 `requires_host_update`。主控重启后重新查询真实状态，
不把历史成功记录当成当前成功。

**首次需要给两端安装包含此机制的宿主版本。当前实际可热加载的仍只有 `encoder-policy`
（声明式 JSON/Wasm）；Agent 执行器、串口/SSH 工具接口、Flutter UI 尚不是独立可加载插件。**
本功能不自动分发整个 EXE/DLL，也不意味着这些功能已经全部插件化。源端仅分发本地确认激活
的、签名仍在接收有效期内的插件发布；普通主程序替换不会凭空产生插件发布。

`tests/plugin_sync.rs` 使用两个本地认证端点和真实签名策略加载，覆盖离线补齐、对象复用、
到达与运行的区分、主控重启后不重发。它不等同于 pc9950 或十台物理主机的部署验收。
新增同步逻辑位于 `plugin_sync.rs` / `plugin_transfer.rs`、更新库 `plugin_bundle.rs` 和产品
`auto_update/peer_sync.rs`。既有路径的必要接点是 Agent 消息派发/能力查询、控制器配置、
CLI 状态查询、用户进程启动，以及无界面 Agent 的更新调度；原有手动整包推送仍走原路径。


本次自动插件同步对既有文件的接入范围（此前未提交的远程开发、头像等改动不属于本次新增）：

| 既有文件 | 运行路径及必要性 |
|---|---|
| Agent `src/lib.rs`、`update_state.rs` | 接入经过配对鉴权的对象复用消息，并查询协议能力、失败隔离和回退保留；旧整包推送仍用原实现。 |
| Agent `src/native.rs`、`cli.rs` | 读取同步开关/主机选择，提供同步器和产品状态命令帮助；旧配置默认值保持可读。 |
| Agent `src/transfer.rs`、`rollout.rs` | 仅扩大内部函数可见性，复用安全落盘和真实运行回执判定，既有算法不改。 |
| 产品 `src/agent_bridge.rs`、`src/auto_update.rs` | 用户进程启动后台同步、MCP 记住控制器路径；显式无界面 Agent 启动更新调度以接收并加载插件。 |
| 更新库 `src/lib.rs` | 导出插件包准备接口；实现独立于既有宿主换装路径。 |
| Agent `Cargo.toml`、`Cargo.lock` | 仅为签名/实际加载集成测试加入已有更新库和 ring 开发依赖；根锁文件恢复原状态，无依赖升级。 |
| 本指南、更新库 `README.md` | 说明自动同步行为、首次宿主安装要求和当前加载能力边界。 |
