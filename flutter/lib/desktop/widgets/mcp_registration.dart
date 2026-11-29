import 'dart:convert';
import 'mcp_diagnostic_text.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import '../../common/desk_tokens.dart';
import '../../models/platform_model.dart';

class McpRegistrationCard extends StatefulWidget {
  final Future<String> Function()? load;
  final Future<String> Function()? diagnose;
  const McpRegistrationCard({this.load, this.diagnose, super.key});

  @override
  State<McpRegistrationCard> createState() => _McpRegistrationCardState();
}

class _McpRegistrationCardState extends State<McpRegistrationCard> {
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
          bind.mainGetCommon(key: 'neardesk-mcp-diagnostics'));
      final result = jsonDecode(raw) as Map<String, dynamic>;
      if (mounted) setState(() => _notice = mcpDiagnosticText(result));
    } catch (error) {
      if (mounted) setState(() => _error = '检查失败：$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _copy() async {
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
      final prompt = result['prompt'];
      if (prompt is! String || prompt.trim().isEmpty) {
        throw const FormatException('NearDesk 未返回有效的 MCP 注册信息');
      }
      await Clipboard.setData(ClipboardData(text: prompt));
      if (mounted) {
        setState(() {
          _notice = '已复制。粘贴给常用 AI Agent，由它完成注册并确认工具可用。';
        });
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
    return Card(
        margin: const EdgeInsets.fromLTRB(16, 12, 16, 8),
        child: Padding(
            padding: const EdgeInsets.all(20),
            child:
                Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Row(children: [
                Icon(Icons.extension_outlined, color: p.accent, size: 22),
                const SizedBox(width: 10),
                const Expanded(
                    child: Text('连接 AI Agent',
                        style: TextStyle(
                            fontSize: 17, fontWeight: FontWeight.w600))),
              ]),
              const SizedBox(height: 10),
              Text('把 NearDesk 的电脑、消息、文件与调试工具交给你的 AI Agent。',
                  style: TextStyle(color: p.muted, height: 1.6)),
              const SizedBox(height: 6),
              Text('复制注册提示词并粘贴给它，一次注册，所有项目可用。',
                  style: TextStyle(color: p.muted, height: 1.6)),
              const SizedBox(height: 16),
              TextButton.icon(
                  key: const ValueKey('check-mcp-diagnostics'),
                  onPressed: _busy ? null : _check,
                  icon: const Icon(Icons.fact_check_outlined, size: 17),
                  label: const Text('检查 MCP 接入')),
              FilledButton.icon(
                  key: const ValueKey('copy-mcp-registration'),
                  onPressed: _busy ? null : _copy,
                  icon: Icon(_busy ? Icons.hourglass_top : Icons.copy_outlined,
                      size: 17),
                  label: Text(_busy ? '正在准备…' : '复制 MCP 注册提示词')),
              if (_notice != null || _error != null) ...[
                const SizedBox(height: 12),
                SelectableText(_error ?? _notice!,
                    style: TextStyle(
                        color: _error != null
                            ? Theme.of(context).colorScheme.error
                            : p.accent,
                        fontSize: 12,
                        height: 1.6)),
              ],
            ])));
  }
}
