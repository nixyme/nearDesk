# 可挂载传输（这台机器能被组成成什么）

> nearDesk 侧的那一级组成。**产品由传输组成，一个传输由手段组成**——手段那一级的目录在
> nearLink 的 `CATALOGUE.md`，两级的文件也不同（`transport-composition.json` vs `composition.json`）。
> **防漂移**：`cargo test -p rustdesk --lib the_transport_doc_is_current` 核对本文与
> `src/transport_composition.rs` 的 `CATALOGUE` 一致。

| 名字 | 是什么 | 可用性读的设置 |
|---|---|---|
| `udp-punch` | UDP 打洞：两侧互探直到一方抵达 | `enable-udp-punch` |
| `tcp-punch` | TCP 打洞：给过 TCP、丢 UDP 的网络 | `enable-tcp-punch` |
| `ipv6-punch` | 优先走可用的公网 IPv6 路径 | `enable-ipv6-punch` |
| `webrtc` | WebRTC 默认仅允许直连。单独配对的 iPhone 和 Mac 可用专属 TURN/TCP | `enable-webrtc` |
| `nearlink` | nearlink 链路：打洞路径 + 引擎自身认证加密 | 复用 `enable-udp-punch`（它本质就是一条 UDP 打洞直连；无独立开关） |

## 组成文件

位置：产品配置目录下的 `transport-composition.json`（`Config::path(...)`）。

```json
{ "version": 1, "mount": ["nearlink", "udp-punch", "tcp-punch"] }
```

- `mount` **缺失** = 内置集（目录里全部）——默认行为与历史一致；
- `mount: []` = 什么都不挂；
- 未知名字**逐名拒绝并列出本构建有什么**；
- 文件读不了 → **报告原因并回落内置集**（不因一个逗号拒绝连接，也不静默忽略）。

## 与设置的关系（**交集**）

闸门是 `设置 && 组成面`：

- **组成面能拿走能力**：不挂 = 这台机器没有它，环境变量也开不出来；
- **组成面不能打开用户关掉的开关**：用户关了 UDP 打洞，挂载它也不会生效。

一句话：用户的选择是地板，组成面是进一步的限制。

## nearlink 传输的开关

`NEARDESK_TRANSPORT` 环境变量是**策略**，**默认（未设置）= nearLink 优先**：nearLink 与老传输
**并行竞速**、先通者胜，既有直连传输仍可参与竞速。默认没有服务器中继回退。

要偏离默认才设这个变量：

- `nearlink` = 显式钉住默认；
- `nearlink-strict` / `nearlink-only` = 只用它，无退路（「会话跑在 nearLink 上」的验证口径）；
- `off` / `rustdesk` / `legacy` = 回到 RustDesk 自有传输；
- 未知值 = 打 warn 并按默认处理（未知名字绝不读成 off）。

**结构**答案（这台机器有没有 nearlink）先问组成面。组成面没挂 nearlink 时，即使用户设了变量，
`mode()` 也返回 `Off` **并打一条 warn**——一个什么都不做的开关比没有开关更糟。

### nearDesk fork 的 Apple 专用配对

两端均需单独配置 `NearDesk_pair.json`，Mac 使用本机配置目录，iPhone 使用应用容器的 Library。文件包含指定 Mac 的设备编号、TURN 主机和凭据、独立配对密钥。禁止提交、打包或分享这个文件。

只有在 iPhone 开启蜂窝直连选项、通过蜂窝网络拨打已配置的 Mac 编号时，WebRTC 分支才改为专属 TURN/TCP。两端核对带时间戳的配对证明，继续执行原有远控认证。其他可用直连传输仍参与竞争并享有优先窗口。中继连接遵循系统路由，服务端能看到双方地址和流量大小。

两端各自通过 TCP 3478 接入同一个隔离的 coturn 容器，UDP 61000–61031 仅在容器内部转发。关闭 iPhone 蜂窝直连选项即可恢复普通拨号。

## 使用自己的电脑协助连接

三台 Windows 电脑均需支持设备借道。在常在线的 A 上，分别连接 B、C 并记住密码，确认已完成配对。
在 A 的两个联系人权限页分别勾选「使用网络与 AI 通道」和「允许这台设备借道本机」。本机的网络通道权限也需开启。
随后从 B 正常连接 C。A 需要能够分别直连两端。B 和 C 之间原有的密码、确认和权限检查继续生效。

直连先启动。若已有 A 提供协助的待机连接，默认等 350 毫秒就并行尝试借道，其他情况使用原有回退等待时间
（默认 2.5 秒）。明确的网络失败可立即尝试借道，身份或授权失败结束本次尝试。
已配对的两端可在登录前再用最多 750 毫秒尝试 IPv6 打洞。优先使用已建立的直连。
经 A 转发时显示「设备中继 · 端到端加密」，占用 A 的上行和下行带宽。A 下线或撤销许可会中断转发，
重连时重新选择路径。终端、端口转发、后台 Agent 和强制仅用 nearLink 的连接不参与。
