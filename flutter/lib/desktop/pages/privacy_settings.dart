import 'dart:convert';
import 'dart:io';
import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';
import '../../models/platform_model.dart';
import 'workspace_preferences.dart';

typedef PrivacyQuery = Future<String> Function(String action);

Future<String> _query(String action) =>
    bind.mainGetCommon(key: 'privacy-data:$action');

class PrivacySettings extends StatefulWidget {
  final PrivacyQuery query;
  final Widget? advanced;
  const PrivacySettings({super.key, this.query = _query, this.advanced});
  @override
  State<PrivacySettings> createState() => _PrivacySettingsState();
}

class _PrivacySettingsState extends State<PrivacySettings> {
  Map<String, dynamic>? _data;
  bool _busy = true;
  String? _message;

  @override
  void initState() {
    super.initState();
    _run('summary');
  }

  Future<void> _run(String action) async {
    if (mounted) {
      setState(() {
        _busy = true;
        _message = null;
      });
    }
    try {
      final result =
          jsonDecode(await widget.query(action)) as Map<String, dynamic>;
      if (result['error'] != null) {
        throw StateError(result['error'].toString());
      }
      if (!mounted) return;
      if (action == 'export') {
        final file = await FilePicker.platform.saveFile(
            dialogTitle: '导出本机记录',
            fileName: 'NearDesk-我的数据.json',
            type: FileType.custom,
            allowedExtensions: ['json']);
        if (file == null) return;
        await File(file).writeAsString(
            const JsonEncoder.withIndent('  ').convert(result),
            flush: true);
        _message = '已导出到 $file';
      } else if (action == 'clear') {
        _message = '已清除本机连接与诊断记录';
      }
      _data = result;
    } catch (e) {
      _message = '操作失败，$e';
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final data = _data;
    return ListView(padding: const EdgeInsets.only(bottom: 20), children: [
      if (_busy)
        const Padding(
          padding: EdgeInsets.fromLTRB(24, 12, 24, 0),
          child: LinearProgressIndicator(minHeight: 2),
        ),
      if (data != null) ...[
        WorkspaceSettingsCard(
          title: '过去 24 小时',
          children: [
            LayoutBuilder(builder: (context, constraints) {
              final narrow = constraints.maxWidth < 520;
              const items = [
                ('records', '更新过的连接记录组', '按网络环境汇总，帮助下次选择可用路径', Icons.route_outlined),
                ('journal', '策略调整记录', '解释本机连接策略的变更与回退', Icons.history_rounded),
                ('units', '生成的连接汇总', '归纳连接结果，用于改进连接成功率', Icons.analytics_outlined),
              ];
              Widget tile((String, String, String, IconData) item) => Container(
                    padding: const EdgeInsets.fromLTRB(14, 12, 14, 12),
                    decoration: BoxDecoration(
                      color: p.surfaceAlt,
                      borderRadius: BorderRadius.circular(10),
                      border: Border.all(color: p.border),
                    ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Row(children: [
                          Icon(item.$4, size: 15, color: p.muted),
                          const SizedBox(width: 6),
                          Expanded(
                            child: Text(item.$2,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(
                                    color: p.muted,
                                    fontSize: 12,
                                    fontWeight: FontWeight.w500)),
                          ),
                        ]),
                        const SizedBox(height: 8),
                        Text(
                          '${data[item.$1]}',
                          style: DeskTokens.mono.copyWith(
                            color: p.text,
                            fontSize: 22,
                            fontWeight: FontWeight.w600,
                            height: 1.1,
                          ),
                        ),
                        const SizedBox(height: 5),
                        Text(item.$3,
                            style: TextStyle(
                                color: p.muted, fontSize: 11.5, height: 1.4)),
                      ],
                    ),
                  );
              if (narrow) {
                return Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    for (final (i, item) in items.indexed) ...[
                      if (i > 0) const SizedBox(height: 8),
                      tile(item),
                    ],
                  ],
                );
              }
              return Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  for (final (i, item) in items.indexed) ...[
                    if (i > 0) const SizedBox(width: 10),
                    Expanded(child: tile(item)),
                  ],
                ],
              );
            }),
            const SizedBox(height: 12),
            Divider(height: 1, color: p.border),
            const SizedBox(height: 4),
            SwitchListTile(
              dense: true,
              contentPadding: const EdgeInsets.symmetric(horizontal: 2),
              title: Text('隐私模式',
                  style: TextStyle(
                      color: p.text,
                      fontSize: 13.5,
                      fontWeight: FontWeight.w600)),
              value: data['private'] == true,
              subtitle: Text('开启后停止收集可选的连接统计，并关闭连接知识上报。',
                  style: TextStyle(color: p.muted, fontSize: 12)),
              onChanged: _busy
                  ? null
                  : (value) => _run(value ? 'enable' : 'disable'),
            ),
            const SizedBox(height: 8),
            Wrap(spacing: 10, runSpacing: 8, children: [
              OutlinedButton.icon(
                onPressed: _busy ? null : () => _run('export'),
                icon: const Icon(Icons.download_outlined, size: 16.5),
                label: const Text('导出 JSON'),
              ),
              OutlinedButton.icon(
                onPressed: _busy ? null : () => _run('clear'),
                style: OutlinedButton.styleFrom(
                  foregroundColor: p.danger,
                  side: BorderSide(color: p.danger.withOpacity(.35)),
                ),
                icon: const Icon(Icons.delete_sweep_outlined, size: 16.5),
                label: const Text('清除本机记录'),
              ),
            ]),
          ],
        ),
      ],
      if (_message != null)
        Align(
          alignment: Alignment.topLeft,
          child: Container(
            constraints: const BoxConstraints(maxWidth: 840),
            margin: const EdgeInsets.fromLTRB(24, 10, 24, 0),
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 9),
            decoration: BoxDecoration(
              color: _message!.startsWith('操作失败')
                  ? p.warningSurface
                  : p.accentSoft,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(
                color: _message!.startsWith('操作失败')
                    ? p.amber.withOpacity(.35)
                    : p.accentBorder,
              ),
            ),
            child: SelectableText(
              _message!,
              style: TextStyle(
                color: _message!.startsWith('操作失败') ? p.amber : p.accent,
                fontSize: 12.5,
              ),
            ),
          ),
        ),
      if (data == null && !_busy)
        Padding(
          padding: const EdgeInsets.fromLTRB(24, 14, 24, 0),
          child: Align(
            alignment: Alignment.centerLeft,
            child: OutlinedButton.icon(
              onPressed: () => _run('summary'),
              icon: const Icon(Icons.refresh_rounded, size: 16),
              label: const Text('重试'),
            ),
          ),
        ),
      if (widget.advanced != null)
        Align(
          alignment: Alignment.topLeft,
          child: Container(
            constraints: const BoxConstraints(maxWidth: 840),
            margin: const EdgeInsets.fromLTRB(24, 10, 24, 4),
            decoration: BoxDecoration(
              color: p.surface,
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: p.border),
              boxShadow: p.subtleShadow,
            ),
            clipBehavior: Clip.antiAlias,
            child: ExpansionTile(
              shape: const Border(),
              collapsedShape: const Border(),
              tilePadding: const EdgeInsets.symmetric(horizontal: 20),
              childrenPadding: const EdgeInsets.fromLTRB(20, 0, 20, 14),
              leading: Icon(Icons.tune_rounded, size: 19, color: p.muted),
              title: Text('高级 / 专业模式',
                  style: TextStyle(
                      color: p.text,
                      fontSize: 14,
                      fontWeight: FontWeight.w600)),
              children: [widget.advanced!],
            ),
          ),
        ),
    ]);
  }
}
