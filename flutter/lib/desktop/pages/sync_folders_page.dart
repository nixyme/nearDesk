import 'dart:io';
import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart' show readableFileSize;
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/common/widgets/transfer_progress_bar.dart';
import 'package:flutter_hbb/models/folder_sync_model.dart';
import 'package:flutter_hbb/models/received_files.dart';
import 'package:path/path.dart' as path;
import '../widgets/sync_volume_space.dart';
import 'workspace_data.dart';

Future<void> openLocalSyncFolder(String root,
    {Future<void> Function(String) launch = openWorkspaceDirectory}) async {
  final directory = Directory(root);
  if (!directory.isAbsolute ||
      !await directory.exists().timeout(const Duration(seconds: 10),
          onTimeout: () => false)) {
    throw FileSystemException('无法访问本机同步目录，请检查路径和磁盘连接', root);
  }
  await launch(directory.path);
}

/// The centreless sync page. Every participant stores the same folder record and runs
/// direct pair rounds with the others; this page is only the owner's editor and every
/// participant's status view.
class SyncFoldersPage extends StatelessWidget {
  final FolderSyncModel model;
  final List<WorkspaceHost> hosts;
  final Future<void> Function(String) openFolder;
  final Future<void> Function(String peer, String absolutePath)? openRemoteFolder;
  final String? Function(String peer)? syncAccessReason;
  final Future<void> Function(String peer, String root)? onVerifySyncAccess;
  final WidgetBuilder? remoteBookmarks;
  const SyncFoldersPage(
      {required this.model, required this.hosts,
      this.openFolder = openLocalSyncFolder, this.openRemoteFolder,
      this.syncAccessReason, this.onVerifySyncAccess,
      this.remoteBookmarks, super.key});

  WorkspaceHost? _host(String id) =>
      hosts.where((host) => host.id == id).firstOrNull;
  String _hostName(String id, SyncFolder folder) {
    if (id == model.deviceId) return '本机';
    final host = _host(id);
    final shared = folder.targetFor(id)?.hostname ?? '';
    if (host != null && host.hostname.isNotEmpty) return host.hostname;
    return shared.isNotEmpty ? shared : '主机名未知（$id）';
  }
  SyncTarget? _self(SyncFolder folder) {
    final id = model.deviceId;
    return id.isEmpty ? null : folder.targetFor(id);
  }

  @override
  Widget build(BuildContext context) => AnimatedBuilder(
      animation: model,
      builder: (context, _) {
        final p = DeskPalette.of(context);
        return Container(
            color: p.background,
            padding: const EdgeInsets.fromLTRB(24, 22, 24, 8),
            child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Wrap(
                      alignment: WrapAlignment.spaceBetween,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      spacing: 16,
                      runSpacing: 10,
                      children: [
                        const DeskSectionHeading(Icons.sync_alt, '同步盘',
                            subtitle: '在本机离线打开和编辑文件，在这里查看各台电脑的同步进度。'),
                        Wrap(spacing: 8, runSpacing: 4, children: [
                          if (remoteBookmarks != null)
                            TextButton.icon(
                                onPressed: () => showDialog<void>(
                                    context: context,
                                    builder: (dialogContext) => AlertDialog(
                                        contentPadding: EdgeInsets.zero,
                                        content: SizedBox(width: 600, height: 440,
                                            child: remoteBookmarks!(dialogContext)),
                                        actions: [
                                          TextButton(
                                              onPressed: () => Navigator.pop(dialogContext),
                                              child: const Text('关闭')),
                                        ])),
                                icon: const Icon(Icons.bookmarks_outlined, size: 16),
                                label: const Text('远程收藏')),
                          FilledButton.icon(
                            key: const ValueKey('new-sync-folder'),
                            onPressed: !model.loaded || model.saving
                                ? null
                                : () => _edit(context),
                            icon: const Icon(Icons.add, size: 17),
                            label: const Text('添加工作目录')),
                        ]),
                      ]),
                  if (model.error != null)
                    Padding(
                        padding: const EdgeInsets.only(top: 12),
                        child: Text(model.error!,
                            style: TextStyle(
                                color: Theme.of(context).colorScheme.error))),
                  const SizedBox(height: 14),
                  Expanded(
                      child: !model.loaded
                          ? Center(
                              child: Text('正在读取同步文件夹…',
                                  style:
                                      TextStyle(color: p.muted, fontSize: 13)))
                          : model.folders.isEmpty
                              ? _empty(context)
                              : ListView.builder(
                                  padding: const EdgeInsets.only(bottom: 12),
                                  itemCount: model.folders.length,
                                  itemBuilder: (_, index) =>
                                      _folder(context, model.folders[index]))),
                ]));
      });

  Widget _empty(BuildContext context) {
    final p = DeskPalette.of(context);
    return Center(
        child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 460),
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              Icon(Icons.create_new_folder_outlined,
                  size: 54, color: p.muted),
              const SizedBox(height: 14),
              Text('还没有同步文件夹',
                  style: TextStyle(
                      color: p.text,
                      fontSize: 18,
                      fontWeight: FontWeight.w600)),
              const SizedBox(height: 8),
              Text(
                  '选择一个工作目录和要同步的电脑。每台电脑都保留一份文件，重新连接后自动同步改动。',
                  textAlign: TextAlign.center,
                  style:
                      TextStyle(color: p.muted, fontSize: 13, height: 1.7)),
              const SizedBox(height: 18),
              FilledButton.icon(
                  key: const ValueKey('new-sync-folder-empty'),
                  onPressed:
                      !model.loaded || model.saving ? null : () => _edit(context),
                  icon: const Icon(Icons.add, size: 17),
                  label: const Text('添加工作目录')),
            ])));
  }

  Widget _folder(BuildContext context, SyncFolder folder) {
    final p = DeskPalette.of(context);
    final state = model.folderStatus(folder.id);
    final history = _history(folder);
    final self = _self(folder);
    final owner = folder.owner == model.deviceId;
    final pending = model.pendingDefinitions(folder.id);
    return Container(
        margin: const EdgeInsets.only(bottom: 16),
        padding: const EdgeInsets.all(20),
        decoration: BoxDecoration(
            color: p.surface,
            border: Border.all(color: p.border),
            borderRadius: BorderRadius.circular(12)),
        child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Wrap(
                  alignment: WrapAlignment.spaceBetween,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  spacing: 12,
                  runSpacing: 8,
                  children: [
                    Row(mainAxisSize: MainAxisSize.min, children: [
                      const DeskIconTile(Icons.folder_shared_outlined,
                          size: 40),
                      const SizedBox(width: 12),
                      Flexible(
                          child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                            Text(folder.name,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(
                                    color: p.text,
                                    fontSize: 16,
                                    fontWeight: FontWeight.w600)),
                            const SizedBox(height: 3),
                            Text('${folderSyncModes[folder.localMode(model.deviceId)]} · 共 ${folder.participants.length} 台电脑'
                                '${self == null ? '' : '（含本机）'}',
                                style: TextStyle(
                                    color: p.muted, fontSize: 12)),
                          ])),
                    ]),
                    Row(mainAxisSize: MainAxisSize.min, children: [
                      if (owner) ...[
                        IconButton(
                            tooltip: folder.paused ? '恢复自动同步' : '暂停自动同步',
                            onPressed: model.saving
                                ? null
                                : () => _change(
                                    context,
                                    () => model.save(folder.copyWith(
                                        paused: !folder.paused))),
                            icon: Icon(
                                folder.paused
                                    ? Icons.play_arrow_rounded
                                    : Icons.pause_rounded,
                                size: 18)),
                        IconButton(
                            tooltip: '同步设置',
                            onPressed: model.saving
                                ? null
                                : () => _edit(context, folder),
                            icon: const Icon(Icons.tune, size: 18)),
                        IconButton(
                            tooltip: '移除同步文件夹（保留文件）',
                            onPressed: model.saving
                                ? null
                                : () => _remove(context, folder),
                            icon: const Icon(Icons.delete_outline_rounded,
                                size: 18)),
                      ] else
                        Padding(
                            padding: const EdgeInsets.symmetric(horizontal: 6),
                            child: Text('设置由创建者管理',
                                style: TextStyle(
                                    color: p.muted, fontSize: 11))),
                    ]),
                  ]),
              const SizedBox(height: 12),
              if (self != null) ...[
                Text(state.message,
                    style: TextStyle(
                        color: state.failed ? p.amber : p.text,
                        fontSize: 15, fontWeight: FontWeight.w600)),
                if (state.completed != null)
                  Text('上次全部同步成功  ${_time(state.completed!)}',
                      style: TextStyle(color: p.muted, fontSize: 12)),
                const SizedBox(height: 12),
                Container(
                    padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
                    decoration: BoxDecoration(color: p.inset,
                        borderRadius: BorderRadius.circular(8)),
                    child: Wrap(alignment: WrapAlignment.spaceBetween,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        spacing: 16, runSpacing: 6, children: [
                      Column(mainAxisSize: MainAxisSize.min,
                          crossAxisAlignment: CrossAxisAlignment.start, children: [
                        Text('本机目录', style: TextStyle(color: p.muted, fontSize: 12)),
                        SelectableText(self.root,
                            style: DeskTokens.mono.copyWith(color: p.text, fontSize: 14)),
                        SyncVolumeSpace(root: self.root),
                      ]),
                      Wrap(spacing: 6, crossAxisAlignment: WrapCrossAlignment.center,
                          children: [
                        FilledButton.tonalIcon(
                            key: ValueKey('open-sync-folder-${folder.id}'),
                            onPressed: () => _change(context, () => openFolder(self.root)),
                            icon: const Icon(Icons.folder_open, size: 18),
                            label: const Text('打开本机目录')),
                        if (history != null)
                          TextButton(
                              onPressed: () => _change(context, () async {
                                    final directory = Directory(history);
                                    if (!await directory.exists()) {
                                      throw StateError('此目录尚无旧版本');
                                    }
                                    await openWorkspaceDirectory(directory.path);
                                  }),
                              child: const Text('打开本机旧版本')),
                      ]),
                    ])),
              ]
              else
                Text('本机不在该同步文件夹中',
                    style: TextStyle(
                        color: Theme.of(context).colorScheme.error,
                        fontSize: 12)),
              if (owner && folder.localRoots.isNotEmpty) ...[
                const SizedBox(height: 10),
                Text('本机镜像目录',
                    style: TextStyle(color: p.muted, fontSize: 12)),
                for (final root in folder.localRoots)
                  _localMirror(context, folder, root),
              ],
              const SizedBox(height: 14),
              Text('其他电脑', style: TextStyle(color: p.text,
                  fontSize: 13, fontWeight: FontWeight.w600)),
              for (final target in folder.participants)
                if (target.peer != self?.peer)
                  _target(context, folder, target),
              if (pending > 0)
                Padding(
                    padding: const EdgeInsets.only(top: 8),
                    child: Text('正在向 $pending 台电脑分发共享记录…',
                        style: TextStyle(color: p.amber, fontSize: 11))),
              Divider(height: 22, color: p.border),
              Text([
                '同步规则  文件变动时同步，空闲时每 ${_idleText(folder.interval)} 检查一次',
                folder.deletions ? '同步删除' : '保留删除文件',
                if (!owner) '由 ${_hostName(folder.owner, folder)} 共享',
              ].join(' · '), style: TextStyle(color: p.muted, fontSize: 12)),
            ]));
  }

  Widget _localMirror(BuildContext context, SyncFolder folder, String root) {
    final p = DeskPalette.of(context);
    final status = model.targetStatus(folder.id, folder.localPairKey(root));
    return Container(
        margin: const EdgeInsets.only(top: 6),
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        decoration: BoxDecoration(
            color: p.inset, borderRadius: BorderRadius.circular(8)),
        child: Row(children: [
          const Icon(Icons.sync_alt, size: 16),
          const SizedBox(width: 8),
          Expanded(
              child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                SelectableText(root,
                    style: DeskTokens.mono.copyWith(color: p.text, fontSize: 13)),
                Text(status.busy ? '正在镜像文件…' : status.message,
                    style: TextStyle(
                        color: status.failed ? p.amber : p.muted,
                        fontSize: 12)),
              ])),
        ]));
  }

  Widget _target(
      BuildContext context, SyncFolder folder, SyncTarget target) {
    final p = DeskPalette.of(context);
    final status = model.targetStatus(folder.id, target.peer);
    final mode = folder.localMode(model.deviceId);
    final host = _host(target.peer);
    final hostLabel = _hostName(target.peer, folder);
    final authReason = syncAccessReason?.call(target.peer);
    final direct = folder.syncsWith(model.deviceId, target.peer);
    final offline = status.outcome == FolderPairOutcome.offline ||
        (status.message == '等待同步' && host?.online == false &&
            host?.standbyTransport == '');
    final message = !direct ? '与创建者电脑同步' : authReason ??
        (offline && !status.failed ? '等待这台电脑上线后同步' : status.message);
    final color = !direct || folder.paused ? p.muted
        : authReason != null || offline ? p.amber
        : status.failed ? p.danger
        : status.busy || status.outcome == FolderPairOutcome.synced ? p.accent : p.muted;
    return Container(
        margin: const EdgeInsets.only(top: 8),
        padding: const EdgeInsets.only(top: 8),
        decoration:
            BoxDecoration(border: Border(top: BorderSide(color: p.border))),
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Padding(
              padding: const EdgeInsets.only(top: 2),
              child: Icon(Icons.computer_outlined, size: 18, color: p.muted)),
          const SizedBox(width: 10),
          Expanded(
              child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                Wrap(spacing: 10, runSpacing: 4,
                    crossAxisAlignment: WrapCrossAlignment.center, children: [
                  Text(hostLabel,
                      style: TextStyle(
                          color: p.text,
                          fontSize: 13,
                          fontWeight: FontWeight.w600)),
                  Text(host?.status ?? '在线状态未知',
                      style: TextStyle(color: p.muted, fontSize: 11)),
                ]),
                const SizedBox(height: 4),
                Wrap(spacing: 14, runSpacing: 4,
                    crossAxisAlignment: WrapCrossAlignment.center, children: [
                  Text(message, style: TextStyle(color: color, fontSize: 13)),
                  if (direct && status.completed != null)
                    Text('上次成功  ${_time(status.completed!)}',
                        style: TextStyle(color: p.muted, fontSize: 12)),
                ]),
                Wrap(spacing: 12, runSpacing: 4, crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      SelectableText(target.root,
                          style: DeskTokens.mono.copyWith(color: p.muted, fontSize: 12)),
                      if (openRemoteFolder != null)
                        TextButton.icon(
                            onPressed: () => _change(context,
                                () => openRemoteFolder!(target.peer, target.root)),
                            icon: const Icon(Icons.folder_open_outlined, size: 15),
                            label: const Text('浏览远端目录')),
                      if (authReason != null && onVerifySyncAccess != null)
                        TextButton.icon(
                            key: ValueKey('verify-folder-${folder.id}-${target.peer}'),
                            onPressed: () => _change(context,
                                () => onVerifySyncAccess!(target.peer, target.root)),
                            icon: const Icon(Icons.key_outlined, size: 15),
                            label: const Text('验证文件访问')),
                    ]),
                const SizedBox(height: 6),
                if (status.busy &&
                    (status.totalBytes == null || status.totalBytes! > 0))
                  Padding(
                      padding: const EdgeInsets.only(bottom: 6),
                      child: TransferProgressBar(
                          finished: status.stagedBytes,
                          total: status.totalBytes,
                          label: '已同步（含复用）')),
                if (status.busy)
                  Wrap(spacing: 14, children: [
                    if (mode != 'receive')
                      Text(
                          '上传 ${readableFileSize(status.uploadBps.toDouble())}/s',
                          style: DeskTokens.mono
                              .copyWith(color: p.text, fontSize: 12)),
                    if (mode != 'send')
                      Text(
                          '下载 ${readableFileSize(status.downloadBps.toDouble())}/s',
                          style: DeskTokens.mono
                              .copyWith(color: p.text, fontSize: 12)),
                  ])
                else if (status.averageBps != null)
                  Text(
                      '本轮平均 ${readableFileSize(status.averageBps!.toDouble())}/s',
                      style: DeskTokens.mono
                          .copyWith(color: p.muted, fontSize: 12)),
              ])),
        ]));
  }

  String? _history(SyncFolder folder) {
    final self = _self(folder);
    final remote = folder.participants
        .where((target) => target.peer != self?.peer)
        .map((target) => model.targetStatus(folder.id, target.peer).history)
        .whereType<String>()
        .firstOrNull;
    if (remote != null) return remote;
    if (folder.owner != model.deviceId) return null;
    return folder.localRoots
        .map((root) =>
            model.targetStatus(folder.id, folder.localPairKey(root)).history)
        .whereType<String>()
        .firstOrNull;
  }

  String _idleText(int seconds) {
    if (seconds % 3600 == 0) return '${seconds ~/ 3600} 小时';
    if (seconds % 60 == 0) return '${seconds ~/ 60} 分钟';
    return '$seconds 秒';
  }

  String _time(DateTime value) {
    final local = value.toLocal();
    final stamp = local.toString().split('.').first;
    return DateUtils.isSameDay(local, model.now().toLocal())
        ? '今天 ${stamp.split(' ').last}' : stamp;
  }

  Future<void> _change(
      BuildContext context, Future<void> Function() action) async {
    try {
      await action();
    } catch (e) {
      if (context.mounted) {
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text('$e')));
      }
    }
  }

  Future<void> _edit(BuildContext context, [SyncFolder? folder]) async {
    await showDialog<void>(
        context: context,
        builder: (_) => SyncFolderDialog(
            model: model, hosts: hosts, folder: folder));
  }

  Future<void> _remove(BuildContext context, SyncFolder folder) async {
    final remove = await showDialog<bool>(
        context: context,
        builder: (c) => AlertDialog(
                title: const DeskSectionHeading(
                    Icons.delete_outline_rounded, '移除同步文件夹'),
                content: Text('停止“${folder.name}”的自动同步。记录会同步到各台电脑，已有文件都会保留。'),
                actions: [
                  TextButton(
                      onPressed: () => Navigator.pop(c, false),
                      child: const Text('取消')),
                  TextButton(
                      onPressed: () => Navigator.pop(c, true),
                      child: const Text('移除同步文件夹'))
                ]));
    if (remove == true && context.mounted) {
      await _change(context, () => model.remove(folder.id));
    }
  }
}

/// Creates or edits one folder record. The owner sets every participant's directory
/// once; the record is pushed to each computer, whose own scheduler then participates.
class SyncFolderDialog extends StatefulWidget {
  final FolderSyncModel model;
  final List<WorkspaceHost> hosts;
  final SyncFolder? folder;
  const SyncFolderDialog(
      {required this.model, required this.hosts, this.folder, super.key});
  @override
  State<SyncFolderDialog> createState() => _SyncFolderDialogState();
}

class _SyncFolderDialogState extends State<SyncFolderDialog> {
  final _name = TextEditingController(),
      _local = TextEditingController(),
      _interval = TextEditingController();
  late final List<WorkspaceHost> _hosts;
  final _selected = <String>{};
  final _roots = <String, TextEditingController>{};
  final _extraLocal = <TextEditingController>[];
  String _mode = 'both';
  late bool _deletions;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final folder = widget.folder;
    final selfId = widget.model.deviceId;
    _name.text = folder?.name ?? '';
    _local.text = folder?.targetFor(selfId)?.root ?? '';
    for (final root in folder?.localRoots ?? const <String>[]) {
      _extraLocal.add(TextEditingController(text: root));
    }
    _interval.text = '${folder?.interval ?? defaultIdleInterval}';
    _mode = folder?.mode ?? 'both';
    _deletions = folder?.deletions ?? defaultSyncDeletions;
    _hosts = [];
    final seen = <String>{selfId};
    for (final host in widget.hosts) {
      if (seen.add(host.id)) _hosts.add(host);
    }
    for (final target in folder?.participants ?? const <SyncTarget>[]) {
      if (target.peer == selfId) continue;
      _selected.add(target.peer);
      _roots[target.peer] = TextEditingController(text: target.root);
      if (seen.add(target.peer)) {
        _hosts.add(WorkspaceHost(
            id: target.peer, name: target.hostname.isEmpty ? '主机名未知（${target.peer}）' : target.hostname,
            hostname: target.hostname, requiresVerification: true));
      }
    }
  }

  @override
  void dispose() {
    _name.dispose();
    _local.dispose();
    _interval.dispose();
    for (final controller in _roots.values) {
      controller.dispose();
    }
    for (final controller in _extraLocal) {
      controller.dispose();
    }
    super.dispose();
  }

  void _toggle(String peer, bool selected) {
    setState(() {
      if (selected) {
        _selected.add(peer);
        _roots.putIfAbsent(peer, TextEditingController.new);
      } else {
        _selected.remove(peer);
      }
    });
  }

  Future<void> _chooseLocal() async {
    final value = await FilePicker.platform.getDirectoryPath(
        dialogTitle: '选择本机同步目录',
        initialDirectory:
            _local.text.trim().isEmpty ? null : _local.text.trim());
    if (value != null && mounted) setState(() => _local.text = value);
  }

  Future<void> _save() async {
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      final local = _local.text.trim();
      if (!await Directory(local).exists()) {
        throw const FormatException('请选择存在的本机目录');
      }
      final localRoots = <String>[];
      for (final controller in _extraLocal) {
        final root = controller.text.trim();
        if (root.isEmpty) continue;
        if (!await Directory(root).exists()) {
          throw const FormatException('请选择存在的本机镜像目录');
        }
        localRoots.add(root);
      }
      final localId = widget.model.deviceId;
      if (localId.isEmpty) {
        throw const FormatException('本机连接码尚未就绪，请稍后重试');
      }
      final targets = <SyncTarget>[];
      for (final host in _hosts) {
        if (!_selected.contains(host.id)) continue;
        final root = _roots[host.id]?.text.trim() ?? '';
        if (root.isEmpty) {
          throw FormatException('请填写“${host.name}”上的目录');
        }
        targets.add(SyncTarget(peer: host.id, root: root, hostname: host.hostname.isNotEmpty
            ? host.hostname : widget.folder?.targetFor(host.id)?.hostname ?? ''));
      }
      final folder = SyncFolder(
          id: widget.folder?.id ??
              '$localId-${DateTime.now().microsecondsSinceEpoch}',
          name: _name.text.trim().isEmpty ? path.basename(local) : _name.text.trim(),
          owner: widget.folder?.owner ?? localId,
          revision: widget.folder?.revision ?? 1,
          mode: _mode,
          interval: int.tryParse(_interval.text) ?? 0,
          paused: widget.folder?.paused ?? false,
          deletions: _deletions,
          localRoots: localRoots,
          participants: [
            SyncTarget(peer: localId, root: local, hostname: widget.folder?.targetFor(localId)?.hostname ?? ''),
            ...targets,
          ]);
      await widget.model.save(folder);
      if (mounted) Navigator.pop(context);
    } catch (e) {
      if (mounted) setState(() => _error = '$e');
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return AlertDialog(
        title: DeskSectionHeading(Icons.sync_alt,
            widget.folder == null ? '添加工作目录' : '同步文件夹设置'),
        content: SizedBox(
            width: 640,
            child: SingleChildScrollView(
                child:
                    Column(mainAxisSize: MainAxisSize.min, children: [
              TextField(
                  key: const ValueKey('sync-folder-local'),
                  controller: _local,
                  onChanged: (_) => setState(() {}),
                  decoration: InputDecoration(
                      labelText: '本机目录',
                      hintText: r'D:\Sync\团队资料 或 /home/me/团队资料',
                      suffixIcon: IconButton(
                          tooltip: '选择本机目录',
                          icon: const Icon(Icons.folder_open),
                          onPressed: _saving ? null : _chooseLocal))),
              for (var i = 0; i < _extraLocal.length; i++)
                Padding(
                    padding: const EdgeInsets.only(top: 8),
                    child: Row(children: [
                      Expanded(
                          child: TextField(
                              key: ValueKey('sync-folder-local-mirror-$i'),
                              controller: _extraLocal[i],
                              decoration: InputDecoration(
                                  labelText: '本机镜像目录 ${i + 1}',
                                  hintText: r'D:\Sync\镜像副本'))),
                      IconButton(
                          tooltip: '移除镜像目录',
                          icon: const Icon(Icons.close, size: 18),
                          onPressed: _saving
                              ? null
                              : () => setState(() {
                                    _extraLocal.removeAt(i).dispose();
                                  })),
                    ])),
              Align(
                  alignment: Alignment.centerLeft,
                  child: TextButton.icon(
                      onPressed: _saving
                          ? null
                          : () => setState(() {
                                _extraLocal.add(TextEditingController());
                              }),
                      icon: const Icon(Icons.add, size: 18),
                      label: const Text('添加本机镜像目录'))),
              const SizedBox(height: 12),
              Divider(color: p.border, height: 24),
              Align(
                  alignment: Alignment.centerLeft,
                  child: Text('参与同步的电脑',
                      style: TextStyle(
                          color: p.text,
                          fontSize: 14,
                          fontWeight: FontWeight.w600))),
              const SizedBox(height: 4),
              Align(
                  alignment: Alignment.centerLeft,
                  child: Text(
                      '为每台电脑指定一个已有目录，路径可以不同。首次连接时可能需要验证对方密码。',
                      style:
                          TextStyle(color: p.muted, fontSize: 12, height: 1.5))),
              const SizedBox(height: 6),
              if (_hosts.isEmpty)
                Padding(
                    padding: const EdgeInsets.symmetric(vertical: 12),
                    child: Text('还没有可选的电脑，请先在左侧添加并验证电脑。',
                        style: TextStyle(color: p.muted, fontSize: 12)))
              else
                for (final host in _hosts)
                  Container(
                      margin: const EdgeInsets.only(top: 6),
                      padding: const EdgeInsets.fromLTRB(10, 2, 10, 8),
                      decoration: BoxDecoration(
                          color: _selected.contains(host.id)
                              ? p.accentSoft
                              : p.inset,
                          borderRadius: BorderRadius.circular(9)),
                      child: Column(children: [
                        CheckboxListTile(
                            key: ValueKey('sync-host-${host.id}'),
                            contentPadding: EdgeInsets.zero,
                            dense: true,
                            value: _selected.contains(host.id),
                            onChanged: _saving
                                ? null
                                : (value) =>
                                    _toggle(host.id, value ?? false),
                            title: Text(host.name,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(
                                    color: p.text,
                                    fontSize: 13,
                                    fontWeight: FontWeight.w500)),
                            subtitle: Text(
                                '${host.id} · ${host.status}${host.requiresVerification ? ' · 需先验证' : ''}',
                                style: TextStyle(
                                    color: p.muted, fontSize: 11))),
                        if (_selected.contains(host.id))
                          Padding(
                              padding: const EdgeInsets.only(
                                  left: 10, right: 4, bottom: 2),
                              child: TextField(
                                  key: ValueKey('sync-root-${host.id}'),
                                  controller: _roots[host.id],
                                  decoration: InputDecoration(
                                      labelText: '“${host.name}”上的目录',
                                      hintText: r'C:\Sync\团队资料 或 /home/me/团队资料',
                                      suffixIcon: host.platform.isNotEmpty &&
                                              (host.platform.toLowerCase() == 'windows') != Platform.isWindows
                                          ? null
                                          : TextButton(
                                              onPressed: _saving || !Directory(_local.text.trim()).isAbsolute
                                                  ? null
                                                  : () => _roots[host.id]!.text = _local.text.trim(),
                                              child: const Text('使用本机路径'))))),
                      ])),
              const SizedBox(height: 10),
              Align(
                  alignment: Alignment.centerLeft,
                  child: Text(
                      '使用新版的设备会同步文件和空目录。可用目录中的 .sync-ignore 排除文件。',
                      style:
                          TextStyle(color: p.muted, fontSize: 11, height: 1.5))),
              ExpansionTile(
                  key: const ValueKey('sync-folder-options'),
                  tilePadding: EdgeInsets.zero,
                  title: const Text('同步选项'),
                  subtitle: Text('${folderSyncModes[_mode]} · ${_deletions ? '同步删除' : '保留删除文件'}'),
                  children: [
                    TextField(
                        key: const ValueKey('sync-folder-name'),
                        controller: _name,
                        decoration: const InputDecoration(
                            labelText: '显示名称（可选）',
                            hintText: '默认使用本机目录名称'),
                        onChanged: (_) => setState(() {})),
                    const SizedBox(height: 12),
                    Row(children: [
                      Expanded(
                          child: DropdownButtonFormField<String>(
                              value: _mode,
                              decoration: const InputDecoration(
                                  labelText: '同步方向',
                                  helperText: '方向以本机为准；每台电脑直接与其它电脑同步。'),
                              items: folderSyncModes.entries
                                  .map((entry) => DropdownMenuItem(
                                      value: entry.key, child: Text(entry.value)))
                                  .toList(),
                              onChanged: _saving
                                  ? null
                                  : (value) => setState(() => _mode = value!))),
                      const SizedBox(width: 12),
                      SizedBox(
                          width: 190,
                          child: TextField(
                              key: const ValueKey('sync-folder-interval'),
                              controller: _interval,
                              keyboardType: TextInputType.number,
                              decoration: const InputDecoration(
                                  labelText: '空闲检查间隔（秒）',
                                  helperText: '有变动立即同步'))),
                    ]),
                    CheckboxListTile(
                        contentPadding: EdgeInsets.zero,
                        title: const Text('同步删除'),
                        subtitle: const Text(
                            '在一台电脑删除已同步的文件，其他电脑也会删除对应副本。删除和覆盖前会保留旧版。'),
                        value: _deletions,
                        onChanged: _saving
                            ? null
                            : (value) =>
                                setState(() => _deletions = value ?? false)),
                  ]),
              if (_error != null)
                Padding(
                    padding: const EdgeInsets.only(top: 10),
                    child: Text(_error!,
                        style: TextStyle(
                            color: Theme.of(context).colorScheme.error))),
            ]))),
        actions: [
          TextButton(
              onPressed: _saving ? null : () => Navigator.pop(context),
              child: const Text('取消')),
          FilledButton(
              key: const ValueKey('save-sync-folder'),
              onPressed: _saving ? null : _save,
              child: Text(_saving ? '保存中…' : '保存同步文件夹')),
        ]);
  }
}
