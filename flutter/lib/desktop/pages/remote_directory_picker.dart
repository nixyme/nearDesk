import 'dart:async';
import 'package:flutter/material.dart';
import 'package:path/path.dart' as path;
import '../../models/file_model.dart';
import '../../models/workspace_files_runtime.dart';

Future<String?> pickRemoteDirectory(BuildContext context, String peer, String initial) =>
    showDialog<String>(context: context,
        builder: (_) => _DirectoryPicker(peer: peer, initial: initial));

class _DirectoryPicker extends StatefulWidget {
  final String peer, initial;
  const _DirectoryPicker({required this.peer, required this.initial});
  @override
  State<_DirectoryPicker> createState() => _DirectoryPickerState();
}

class _DirectoryPickerState extends State<_DirectoryPicker> {
  late final NativeFolderSyncRun _session;
  final _done = Completer<void>();
  FileFetcher? _files;
  FileDirectory? _current;
  bool _windows = false, _loading = true;
  String? _error;
  path.Context get _paths => _windows ? path.windows : path.posix;

  @override
  void initState() {
    super.initState();
    _session = NativeFolderSyncRun.browse(widget.peer, (files, windows) async {
      if (!mounted) return;
      _files = files;
      _windows = windows;
      final initial = widget.initial.trim();
      await _open(_paths.isAbsolute(initial) ? initial : '/');
      await _done.future;
    });
    _session.result.then<void>((_) {}, onError: (Object e) {
      if (mounted) setState(() { _error = e.toString(); _loading = false; _files = null; });
    });
  }

  Future<void> _open(String name) async {
    final files = _files;
    if (files == null) return;
    setState(() { _loading = true; _error = null; });
    try {
      final dir = await files.fetchDirectory(name, false, false);
      if (mounted) setState(() => _current = dir);
    } catch (e) {
      if (mounted) setState(() => _error = e.toString());
    } finally {
      if (mounted) setState(() => _loading = false);
    }
  }

  @override
  void dispose() {
    _done.complete();
    _session.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final current = _current;
    final location = current?.path ?? '';
    final parent = _paths.dirname(location);
    final canRead = !_loading && _files != null;
    final canSelect = canRead && _error == null && _paths.isAbsolute(location)
        && !(_windows && location == '/');
    return AlertDialog(title: const Text('选择对方目录'), content: SizedBox(
      width: 450, height: 340, child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Row(children: [
          IconButton(tooltip: '上一级', icon: const Icon(Icons.arrow_upward),
              onPressed: !canRead || location.isEmpty || location == '/' ? null :
                  () => _open(parent == location && _windows ? '/' : parent)),
          Expanded(child: SelectableText(location.isEmpty ? widget.peer : location)),
        ]),
        if (_loading) const LinearProgressIndicator(),
        if (_error != null) ...[
          SelectableText(_error!),
          if (canRead) TextButton(onPressed: () => _open('/'), child: const Text('返回根目录')),
        ],
        if (current != null) Expanded(child: ListView(children: [
          for (final entry in current.entries.where((e) => e.isDirectory || e.isDrive))
            ListTile(dense: true, leading: const Icon(Icons.folder_outlined), title: Text(entry.name),
                onTap: !canRead ? null : () =>
                    _open(entry.isDrive ? _paths.join(entry.name + _paths.separator)
                        : _paths.join(location, entry.name))),
        ])),
      ])), actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('取消')),
        FilledButton(onPressed: canSelect ? () => Navigator.pop(context, location) : null,
            child: const Text('选择此目录')),
      ]);
  }
}
