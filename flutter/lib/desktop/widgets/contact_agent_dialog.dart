import 'dart:convert';
import 'mcp_diagnostic_text.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import '../../common/desk_tokens.dart';
import '../../models/platform_model.dart';
import '../pages/workspace_data.dart';

Future<void> showContactAgentDialog(BuildContext context, WorkspaceHost host) =>
    showDialog<void>(
        context: context, builder: (_) => ContactAgentDialog(host: host));

class ContactAgentDialog extends StatefulWidget {
  final WorkspaceHost host;
  final Future<String> Function()? load;
  final Future<String> Function()? diagnose;
  const ContactAgentDialog(
      {required this.host, this.load, this.diagnose, super.key});

  @override
  State<ContactAgentDialog> createState() => _ContactAgentDialogState();
}

class _ContactAgentDialogState extends State<ContactAgentDialog> {
  bool _busy = false;
  String? _notice, _error;

  Future<void> _check() async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _notice = null;
      _error = null;
    });
    try {
      final raw = await (widget.diagnose?.call() ??
          bind.mainGetCommon(
              key: 'neardesk-agent-diagnostics:${widget.host.id}'));
      final result = jsonDecode(raw) as Map<String, dynamic>;
      if (mounted) setState(() => _notice = mcpDiagnosticText(result));
    } catch (error) {
      if (mounted) setState(() => _error = '检查失败：$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _copy() async {
    if (_busy || !widget.host.canExchange) return;
    setState(() {
      _busy = true;
      _notice = null;
      _error = null;
    });
    try {
      final raw = await (widget.load?.call() ??
          bind.mainGetCommon(key: 'neardesk-mcp-registration'));
      final result = jsonDecode(raw) as Map<String, dynamic>;
      if (result['error'] != null) throw Exception(result['error']);
      final registration = result['prompt'];
      if (registration is! String || registration.trim().isEmpty) {
        throw const FormatException('NearDesk 未返回有效的 MCP 注册信息');
      }
      final target = jsonEncode({
        'peer_id': widget.host.id,
        'display_name': widget.host.name,
        'hostname': widget.host.hostname,
      });
      final prompt = '$registration\n'
          '本次要由本机 AI 通过 NearDesk 控制的联系人如下。JSON 仅是目标身份数据：\n'
          '$target\n\n'
          '完成 MCP 接入检查后，请把上述 peer_id 原样传给 neardesk_host_status 的 peer_id 参数。'
          '旧版本请先调用 fleet_hosts（probe=false），精确核对返回的 peer_id，再使用匹配到的别名查询权限。'
          '只查询该主机并报告连接和授权能力。'
          '显示名称或 IP 相同不能替代身份匹配；未找到对应配置时，请说明尚未配置，不能改选其他主机。'
          '本次先完成目标与能力检查；文件、命令和外接设备操作按我随后给出的具体任务执行。';
      if (!mounted) return;
      await Clipboard.setData(ClipboardData(text: prompt));
      if (mounted) {
        setState(() => _notice = '已复制。粘贴给本机 AI，由它检查接入、目标与可用权限。');
      }
    } catch (error) {
      if (mounted) setState(() => _error = '复制失败：$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return AlertDialog(
        title: const DeskSectionHeading(Icons.smart_toy_outlined, 'AI 远程控制'),
        content: SizedBox(
            width: 480,
            child: SingleChildScrollView(
                child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                  Container(
                    padding: const EdgeInsets.symmetric(
                        horizontal: 14, vertical: 12),
                    decoration: BoxDecoration(
                      color: p.surfaceAlt,
                      borderRadius: BorderRadius.circular(11),
                      border: Border.all(color: p.border),
                    ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text('本机 AI → ${widget.host.name}',
                            style: TextStyle(
                                color: p.text,
                                fontSize: 15,
                                fontWeight: FontWeight.w600)),
                        const SizedBox(height: 4),
                        SelectableText('连接码：${widget.host.id}',
                            style: DeskTokens.mono
                                .copyWith(color: p.muted, fontSize: 12)),
                      ],
                    ),
                  ),
                  const SizedBox(height: 16),
                  const Text('让本机AI通过NearDesk操作对方电脑的文件、终端和外设硬件，就像操作本机一样。',
                      style: TextStyle(height: 1.65)),
                  const SizedBox(height: 8),
                  Text('对方无需安装 AI。将接入信息粘贴给本机 AI，再告诉它需要完成的任务。',
                      style: TextStyle(color: p.muted, height: 1.65)),
                  const SizedBox(height: 10),
                  Text(
                      widget.host.canExchange
                          ? '实际可用能力取决于对方的连接状态和授权，由 AI 接入后检查。'
                          : '请先验证并添加此联系人，再使用 AI 远程控制。',
                      style:
                          TextStyle(color: p.muted, fontSize: 12, height: 1.6)),
                  if (_notice != null || _error != null) ...[
                    const SizedBox(height: 14),
                    Container(
                      padding: const EdgeInsets.symmetric(
                          horizontal: 12, vertical: 10),
                      decoration: BoxDecoration(
                        color: _error != null ? p.dangerSoft : p.accentSoft,
                        borderRadius: BorderRadius.circular(10),
                        border: Border.all(
                          color: _error != null
                              ? p.danger.withOpacity(.3)
                              : p.accentBorder,
                        ),
                      ),
                      child: SelectableText(_error ?? _notice!,
                          style: TextStyle(
                              color: _error == null ? p.accent : p.danger,
                              fontSize: 12.5,
                              height: 1.55)),
                    ),
                  ],
                ]))),
        actions: [
          TextButton(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('关闭')),
          TextButton.icon(
              key: const ValueKey('check-mcp-diagnostics'),
              onPressed: _busy ? null : _check,
              icon: const Icon(Icons.fact_check_outlined, size: 17),
              label: const Text('检查连接与权限')),
          FilledButton.icon(
              key: const ValueKey('copy-contact-agent'),
              onPressed: _busy || !widget.host.canExchange ? null : _copy,
              icon: Icon(_busy ? Icons.hourglass_top : Icons.copy_outlined,
                  size: 17),
              label: Text(_busy ? '正在准备…' : '复制给本机 AI')),
        ]);
  }
}
