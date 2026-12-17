import 'dart:convert';
import 'remote_directory_picker.dart';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:path/path.dart' as path;

import 'workspace_data.dart';

const remoteFoldersOption = 'workspace-remote-folders';

class RemoteFoldersPage extends StatefulWidget {
  final List<WorkspaceHost> hosts;
  final String Function() read;
  final Future<void> Function(String value) write;
  final Future<void> Function(String peer, String root) open;

  const RemoteFoldersPage({
    required this.hosts,
    required this.read,
    required this.write,
    required this.open,
    super.key,
  });

  @override
  State<RemoteFoldersPage> createState() => _RemoteFoldersPageState();
}

typedef _Folder = ({String peer, String root});

class _RemoteFoldersPageState extends State<RemoteFoldersPage> {
  List<_Folder> folders = [];
  String? loadError;
  bool saving = false;
  final opening = <_Folder>{};

  @override
  void initState() {
    super.initState();
    load();
  }

  List<_Folder> readFolders() {
    final raw = widget.read();
    if (raw.isEmpty) return [];
    return (jsonDecode(raw) as List)
        .map((row) {
          final peer = row['peer'] as String;
          final root = row['root'] as String;
          if (peer.isEmpty || !_absolute(root)) {
            throw const FormatException('远程目录记录无效');
          }
          return (peer: peer, root: root);
        })
        .toSet()
        .toList();
  }

  void load() {
    try {
      folders = readFolders();
      loadError = null;
    } catch (error) {
      loadError = '无法读取收藏的远程目录：$error';
    }
  }

  Future<void> change(_Folder folder, {required bool add}) async {
    if (saving) return;
    setState(() => saving = true);
    try {
      final next = readFolders();
      if (add) {
        if (!next.contains(folder)) next.add(folder);
      } else {
        next.remove(folder);
      }
      await widget.write(jsonEncode([
        for (final entry in next) {'peer': entry.peer, 'root': entry.root}
      ]));
      if (mounted) setState(() => folders = next);
    } catch (error) {
      if (mounted) _showError('保存远程目录失败：$error');
    } finally {
      if (mounted) setState(() => saving = false);
    }
  }

  void _showError(String message) {
    ScaffoldMessenger.of(context)
        .showSnackBar(SnackBar(content: Text(message)));
  }

  Future<void> browse(_Folder folder) async {
    if (opening.contains(folder)) return;
    setState(() => opening.add(folder));
    try {
      await widget.open(folder.peer, folder.root);
    } catch (error) {
      if (mounted) _showError('无法打开远程目录：$error');
    } finally {
      if (mounted) setState(() => opening.remove(folder));
    }
  }

  Future<void> add() async {
    final hosts = widget.hosts.where((h) => h.canExchange).toList();
    if (hosts.isEmpty) {
      _showError('请先在“电脑”中添加并验证一台电脑。');
      return;
    }
    final folder = await showDialog<_Folder>(
      context: context,
      builder: (_) => _ChooseRemoteFolder(hosts: hosts),
    );
    if (mounted && folder != null) await change(folder, add: true);
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return ListView(
      padding: const EdgeInsets.fromLTRB(24, 22, 24, 16),
      children: [
        Wrap(
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 12,
          runSpacing: 8,
          children: [
            const DeskSectionHeading(Icons.folder_open, '远程目录',
                subtitle: '文件留在原电脑。连接后浏览，需要离线使用时再下载。'),
            FilledButton.icon(
              onPressed: saving || loadError != null ? null : add,
              icon: const Icon(Icons.add, size: 17),
              label: const Text('添加远程目录'),
            ),
          ],
        ),
        const SizedBox(height: 16),
        if (loadError != null)
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 12),
            decoration: BoxDecoration(
              color: p.warningSurface,
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: p.amber.withOpacity(.35)),
            ),
            child: Row(children: [
              Icon(Icons.error_outline_rounded, color: p.amber, size: 18),
              const SizedBox(width: 10),
              Expanded(
                  child: Text(loadError!,
                      style: TextStyle(color: p.amber, fontSize: 12.5))),
              TextButton(
                  onPressed: () => setState(load), child: const Text('重试')),
            ]),
          )
        else if (folders.isEmpty)
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 24, vertical: 28),
            decoration: BoxDecoration(
              color: p.surface,
              borderRadius: BorderRadius.circular(14),
              border: Border.all(color: p.border),
              boxShadow: p.subtleShadow,
            ),
            child: Column(children: [
              const DeskIconTile(Icons.bookmarks_outlined, size: 44),
              const SizedBox(height: 12),
              Text('可以添加工作站上的资料目录，从这台电脑按需取文件。',
                  textAlign: TextAlign.center,
                  style: TextStyle(color: p.muted, fontSize: 13)),
            ]),
          )
        else
          for (final folder in folders) _row(folder, p),
      ],
    );
  }

  Widget _row(_Folder folder, DeskPalette p) {
    final host = widget.hosts.where((h) => h.id == folder.peer).firstOrNull;
    final canOpen =
        host != null && host.canExchange && !opening.contains(folder);
    return Container(
      margin: const EdgeInsets.only(bottom: 10),
      decoration: BoxDecoration(
        color: p.surface,
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: p.border),
        boxShadow: p.subtleShadow,
      ),
      child: ListTile(
        contentPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 6),
        leading: const DeskIconTile(Icons.folder_outlined, size: 38),
        title: Text(host?.name ?? folder.peer,
            style: TextStyle(
                color: p.text, fontSize: 14, fontWeight: FontWeight.w600)),
        subtitle: Padding(
          padding: const EdgeInsets.only(top: 4),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SelectableText(folder.root,
                  style: DeskTokens.mono.copyWith(color: p.text, fontSize: 12)),
              const SizedBox(height: 2),
              Text(host?.status ?? '这台电脑已从列表移除',
                  style: TextStyle(color: p.muted, fontSize: 11.5)),
            ],
          ),
        ),
        trailing: Wrap(
          spacing: 4,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: [
            IconButton(
              tooltip: '浏览远程目录',
              padding: EdgeInsets.zero,
              constraints: const BoxConstraints.tightFor(width: 34, height: 34),
              splashRadius: 18,
              style: IconButton.styleFrom(
                fixedSize: const Size(34, 34),
                shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(8)),
              ),
              onPressed: canOpen ? () => browse(folder) : null,
              icon: const Icon(Icons.folder_open, size: 18.5),
            ),
            IconButton(
              tooltip: '移除收藏',
              padding: EdgeInsets.zero,
              constraints: const BoxConstraints.tightFor(width: 34, height: 34),
              splashRadius: 18,
              style: IconButton.styleFrom(
                fixedSize: const Size(34, 34),
                shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(8)),
              ),
              onPressed: saving ? null : () => change(folder, add: false),
              icon: Icon(Icons.bookmark_remove_outlined,
                  size: 18.5, color: p.muted),
            ),
          ],
        ),
      ),
    );
  }
}

bool _absolute(String value) {
  if (value.isEmpty || value.contains(RegExp(r'[\x00-\x1f]'))) return false;
  if (value.startsWith('/')) return path.posix.isAbsolute(value);
  return RegExp(r'^[a-zA-Z]:[\\/]|^\\\\[^\\/?\.][^\\/]*\\[^\\/]+')
      .hasMatch(value);
}

class _ChooseRemoteFolder extends StatefulWidget {
  final List<WorkspaceHost> hosts;
  const _ChooseRemoteFolder({required this.hosts});

  @override
  State<_ChooseRemoteFolder> createState() => _ChooseRemoteFolderState();
}

class _ChooseRemoteFolderState extends State<_ChooseRemoteFolder> {
  late String peer = widget.hosts.first.id;
  final root = TextEditingController();
  String? error;

  @override
  void dispose() {
    root.dispose();
    super.dispose();
  }

  void submit() {
    final value = root.text.trim();
    if (!_absolute(value)) {
      setState(() => error = '请输入这台电脑上的完整目录路径');
      return;
    }
    Navigator.of(context).pop((peer: peer, root: value));
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
        title: const DeskSectionHeading(Icons.bookmark_add_outlined, '添加远程目录'),
        content: SizedBox(
          width: 400,
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            DropdownButtonFormField<String>(
              value: peer,
              isExpanded: true,
              decoration: const InputDecoration(labelText: '电脑'),
              items: [
                for (final h in widget.hosts)
                  DropdownMenuItem(value: h.id, child: Text(h.name)),
              ],
              onChanged: (value) {
                if (value != null && value != peer) setState(() { peer = value; root.clear(); error = null; });
              },
            ),
            const SizedBox(height: 12),
            TextField(
              controller: root,
              decoration: InputDecoration(
                labelText: '远程目录',
                suffixIcon: IconButton(tooltip: '浏览对方目录', icon: const Icon(Icons.folder_open),
                    onPressed: () async {
                      final selected = await pickRemoteDirectory(context, peer, root.text);
                      if (mounted && selected != null) setState(() { root.text = selected; error = null; });
                    }),
                hintText: r'例如 D:\Projects 或 /home/me/projects',
                errorText: error,
              ),
              onSubmitted: (_) => submit(),
            ),
          ]),
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(context), child: const Text('取消')),
          FilledButton(onPressed: submit, child: const Text('添加')),
        ],
      );
}
