import 'dart:async';

import 'package:desktop_drop/desktop_drop.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';

typedef WorkspaceDropHandler = FutureOr<void> Function(List<String> paths);

/// desktop_drop handles native OS file drops, including Explorer directories.
class WorkspaceFileDrop extends StatefulWidget {
  final Widget child;
  final String name;
  final bool verificationRequired;
  final WorkspaceDropHandler onPaths;
  const WorkspaceFileDrop(
      {required this.child,
      required this.name,
      required this.onPaths,
      this.verificationRequired = false,
      super.key});
  @override
  State<WorkspaceFileDrop> createState() => _WorkspaceFileDropState();
}

class _WorkspaceFileDropState extends State<WorkspaceFileDrop> {
  bool _hover = false;
  bool _busy = false;
  String? _feedback;
  Timer? _feedbackTimer;

  @override
  void dispose() {
    _feedbackTimer?.cancel();
    super.dispose();
  }

  Future<void> _submit(List<String> paths) async {
    if (_busy) return;
    if (paths.isEmpty) {
      if (mounted) setState(() => _feedback = '没有读到可发送的文件或文件夹');
      return;
    }
    _feedbackTimer?.cancel();
    setState(() {
      _busy = true;
      _feedback = null;
    });
    try {
      await widget.onPaths(paths);
      if (!mounted) return;
      setState(() {
        _busy = false;
        _feedback = widget.verificationRequired
            ? '已请求验证这台电脑 · 验证后重试发送'
            : '已加入发送队列 · ${paths.length} 项';
      });
    } catch (error) {
      if (!mounted) return;
      final message = error
          .toString()
          .replaceFirst(RegExp(r'^(Exception|StateError):\s*'), '');
      setState(() {
        _busy = false;
        _feedback = message.isEmpty
            ? '发送失败，请使用“发送文件”重试'
            : '发送失败 · $message · 可点击“发送文件”重试';
      });
    }
    _feedbackTimer = Timer(const Duration(seconds: 4), () {
      if (mounted) setState(() => _feedback = null);
    });
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final label = widget.verificationRequired
        ? '验证后即可发送'
        : _busy
            ? '正在加入发送队列…'
            : '松开发送到 ${widget.name}';
    return DropTarget(
      enable:
          TickerMode.of(context) && (ModalRoute.of(context)?.isCurrent ?? true),
      onDragEntered: (_) {
        if (!_busy) setState(() => _hover = true);
      },
      onDragExited: (_) {
        if (!_busy) setState(() => _hover = false);
      },
      onDragDone: (details) {
        setState(() => _hover = false);
        final paths = details.files
            .map((file) => file.path)
            .where((p) => p.isNotEmpty)
            .toList();
        unawaited(_submit(paths));
      },
      child: Stack(children: [
        widget.child,
        if (_hover || _busy)
          Positioned.fill(
              child: IgnorePointer(
                  child: Container(
                      decoration: BoxDecoration(
                          color: p.accentSoft.withOpacity(.96),
                          border: Border.all(color: p.accent, width: 2),
                          borderRadius: BorderRadius.circular(12)),
                      padding: const EdgeInsets.all(16),
                      child: LayoutBuilder(builder: (context, bounds) {
                        if (bounds.maxHeight < 100) {
                          return Row(children: [
                            Icon(
                                _busy
                                    ? Icons.hourglass_top
                                    : Icons.file_upload_outlined,
                                color: p.accent,
                                size: 20),
                            const SizedBox(width: 8),
                            Expanded(
                                child: Text(label,
                                    maxLines: 2,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                        color: p.accent,
                                        fontSize: 12,
                                        fontWeight: FontWeight.w600))),
                          ]);
                        }
                        return Column(
                            mainAxisAlignment: MainAxisAlignment.center,
                            children: [
                              Icon(
                                  _busy
                                      ? Icons.hourglass_top
                                      : Icons.file_upload_outlined,
                                  color: p.accent,
                                  size: 30),
                              const SizedBox(height: 8),
                              Text(label,
                                  textAlign: TextAlign.center,
                                  style: TextStyle(
                                      color: p.accent,
                                      fontWeight: FontWeight.w600)),
                              const SizedBox(height: 5),
                              Text(
                                  widget.verificationRequired
                                      ? '松开以验证这台电脑'
                                      : '文件或文件夹 · 保存到对方接收目录',
                                  textAlign: TextAlign.center,
                                  style:
                                      TextStyle(color: p.muted, fontSize: 11)),
                            ]);
                      })))),
        if (_feedback != null)
          Positioned(
              left: 16,
              right: 16,
              bottom: 16,
              child: IgnorePointer(
                  child: DecoratedBox(
                      decoration: BoxDecoration(
                          color: p.surfaceElevated,
                          border: Border.all(color: p.outline),
                          borderRadius: BorderRadius.circular(9),
                          boxShadow: p.floatingShadow),
                      child: Padding(
                          padding: const EdgeInsets.symmetric(
                              horizontal: 12, vertical: 9),
                          child: Row(children: [
                            Icon(
                                _feedback!.startsWith('发送失败')
                                    ? Icons.error_outline_rounded
                                    : Icons.check_circle_outline_rounded,
                                size: 16,
                                color: _feedback!.startsWith('发送失败')
                                    ? p.amber
                                    : p.success),
                            const SizedBox(width: 8),
                            Expanded(
                                child: Text(_feedback!,
                                    maxLines: 2,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                        color: p.text,
                                        fontSize: 12,
                                        fontWeight: FontWeight.w600))),
                          ]))))),
      ]),
    );
  }
}
