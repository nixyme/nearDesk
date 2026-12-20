# NearDesk AI Managed Host Bootstrap

这份说明对应 `nearDesk` 中的第一阶段实现。7950 作为控制中心保存 AI Managed Host 策略，受管 Windows 主机通过已配对的 NearDesk Agent 接收受授权的 Bootstrap 请求。

## 安全边界

- 只有已配对控制器公钥可以到达远端 `development` 通道。
- 控制中心策略中的主机还必须显式设置 `trusted: true`。
- `neardesk_bootstrap_host` 默认 `dry_run=true`。
- 正式执行必须同时提供 `allowed_operations`，远端授权还必须允许对应操作。
- 远端脚本先检查管理员或 SYSTEM 完整性，再执行系统修改。
- 私钥只保留在控制中心，远端只接收 Ed25519 公钥。
- sshd 配置和 Codex TOML 采用受控区块或逐项修改，保留未知内容。
- 每次应用都会创建 NearDesk 备份和追加式审计记录。检测到文件在应用后被其他程序修改时，回滚返回 `rollback_conflict`。

## 受管主机授权

远端 Agent Host 配置的 `development.controllers` 中，为 7950 的控制器公钥增加明确授权。下面的字段只授予能力，不代表控制中心已经信任某一台主机。

```json
{
  "development": {
    "controllers": {
      "<7950 controller public key>": {
        "managed_host": {
          "bootstrap": true,
          "ssh": true,
          "firewall": true,
          "codex": true,
          "key_rotation": true
        }
      }
    }
  }
}
```

## 控制中心策略

控制器配置可以显式指定三个 NearDesk 管理文件。省略时使用 Windows 的 `C:\ProgramData\NearDesk\managed-hosts`，SSH 客户端配置默认使用当前用户的 `.ssh\config`。

```json
{
  "managed_hosts": {
    "policy_file": "managed-hosts/policy.json",
    "audit_file": "managed-hosts/audit.jsonl",
    "ssh_config": "C:/Users/Administrator/.ssh/config"
  }
}
```

策略中的主机需要填写 `peer`、`trusted`、SSH 用户、公钥、控制中心允许的来源地址以及可选 Codex 配置路径。`neardesk_set_policy` 使用小范围 `patch`，只修改 NearDesk 自己的策略文件。

## MCP 操作

- `neardesk_managed_hosts` 查询主机状态，可选执行只读实时探测
- `neardesk_get_policy` 读取策略和实际文件路径
- `neardesk_set_policy` 增量设置控制中心、重试参数和主机信任
- `neardesk_bootstrap_host` 预览或应用 Windows Bootstrap
- `neardesk_verify_host` 执行只读健康验证
- `neardesk_rollback_host` 使用备份回滚一次应用
- `neardesk_rotate_keys` 先加入新公钥并验证，旧公钥默认保留

第一阶段的远端验证覆盖主机名、管理员身份、完整性级别、OpenSSH、sshd 语法、授权公钥、防火墙规则和 Codex 值。LAN、Tailscale 以及 NearDesk 代理路径的连接矩阵由控制中心后续回归调用补齐，不能把远端本地检查单独当成完整端到端成功。
