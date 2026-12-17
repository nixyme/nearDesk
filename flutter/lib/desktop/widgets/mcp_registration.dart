import 'dart:convert';
import 'dart:io';
import 'mcp_diagnostic_text.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import '../../common/desk_tokens.dart';
import '../../models/platform_model.dart';

class McpRegistrationCard extends StatefulWidget {
  final Future<String> Function()? load;
  final Future<String> Function()? diagnose;
  final Future<void> Function(String)? register;
  const McpRegistrationCard({this.load, this.diagnose, this.register, super.key});

  @override
  State<McpRegistrationCard> createState() => _McpRegistrationCardState();
}

class _McpRegistrationCardState extends State<McpRegistrationCard> {
  bool _busy = false;
  String? _notice, _error;
  static const clients = {'codex': 'Codex', 'cursor': 'Cursor', 'claude-desktop': 'Claude Desktop'};

  Future<void> _register(String client) async {
    if (_busy) return;
    setState(() { _busy = true; _notice = _error = null; });
    try {
      if (widget.register != null) {
        await widget.register!(client);
      } else {
        final result = await Process.run(Platform.resolvedExecutable,
            ['--agent', 'register-mcp', client], stdoutEncoding: utf8, stderrEncoding: utf8);
        if (result.exitCode != 0) throw Exception(result.stderr.toString().trim());
        final receipt = jsonDecode(result.stdout.toString());
        if (receipt is! Map || receipt['client'] != client || receipt['config'] is! String) {
          throw const FormatException('未收到客户端配置回执');
        }
      }
      if (mounted) setState(() => _notice = '已配置 ${clients[client]}。重新打开该客户端以加载 NearDesk 工具。');
    } catch (error) {
      if (mounted) setState(() => _error = '注册失败：$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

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
    return Align(
      alignment: Alignment.topLeft,
      child: Container(
        constraints: const BoxConstraints(maxWidth: 840),
        margin: const EdgeInsets.fromLTRB(24, 10, 24, 4),
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 16),
        decoration: BoxDecoration(
          color: p.surface,
          borderRadius: BorderRadius.circular(12),
          border: Border.all(color: p.border),
          boxShadow: p.cardShadow,
        ),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          const DeskSectionHeading(
            Icons.extension_outlined,
            '连接 AI Agent',
            subtitle: '把 NearDesk 的电脑、消息、文件与调试工具交给 AI Agent；可一键注册本机客户端，或复制提示词用于 WSL 等环境。',
          ),
          const SizedBox(height: 14),
          Wrap(
            spacing: 10,
            runSpacing: 10,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              FilledButton.icon(
                key: const ValueKey('copy-mcp-registration'),
                style: FilledButton.styleFrom(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 14, vertical: 9),
                  minimumSize: const Size(0, 36),
                ),
                onPressed: _busy ? null : _copy,
                icon: Icon(_busy ? Icons.hourglass_top : Icons.copy_outlined,
                    size: 16),
                label: Text(_busy ? '正在准备…' : '复制 MCP 注册提示词'),
              ),
              PopupMenuButton<String>(
                key: const ValueKey('register-local-mcp'),
                enabled: !_busy,
                tooltip: '注册本机客户端',
                onSelected: _register,
                itemBuilder: (_) => clients.entries
                    .where((e) =>
                        e.key != 'claude-desktop' ||
                        Platform.isWindows ||
                        Platform.isMacOS)
                    .map((e) => PopupMenuItem(value: e.key, child: Text(e.value)))
                    .toList(),
                child: Container(
                  height: 36,
                  padding: const EdgeInsets.symmetric(horizontal: 13),
                  decoration: BoxDecoration(
                    color: p.surface,
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(color: p.outline),
                  ),
                  child: Row(mainAxisSize: MainAxisSize.min, children: [
                    Icon(Icons.smart_toy_outlined, size: 15.5, color: p.text),
                    const SizedBox(width: 7),
                    Text('注册本机客户端',
                        style: TextStyle(
                            color: p.text,
                            fontSize: 13,
                            fontWeight: FontWeight.w500)),
                    const SizedBox(width: 3),
                    Icon(Icons.expand_more_rounded, size: 16, color: p.muted),
                  ]),
                ),
              ),
              OutlinedButton.icon(
                key: const ValueKey('check-mcp-diagnostics'),
                style: OutlinedButton.styleFrom(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 13, vertical: 9),
                  minimumSize: const Size(0, 36),
                ),
                onPressed: _busy ? null : _check,
                icon: const Icon(Icons.fact_check_outlined, size: 16),
                label: const Text('检查 MCP 接入'),
              ),
            ],
          ),
          if (_notice != null || _error != null) ...[
            const SizedBox(height: 14),
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              decoration: BoxDecoration(
                color: _error != null ? p.dangerSoft : p.accentSoft,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(
                  color: _error != null
                      ? p.danger.withOpacity(.3)
                      : p.accentBorder,
                ),
              ),
              child: SelectableText(
                _error ?? _notice!,
                style: TextStyle(
                  color: _error != null ? p.danger : p.accent,
                  fontSize: 12.5,
                  height: 1.55,
                ),
              ),
            ),
          ],
        ]),
      ),
    );
  }
}
