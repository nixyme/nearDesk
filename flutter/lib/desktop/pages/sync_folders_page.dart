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
import 'remote_directory_picker.dart';
import 'sync_folder_tools.dart';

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

  String _localHostName(SyncTarget self) {
    if (self.hostname.isNotEmpty) return self.hostname;
    final host = Platform.localHostname.trim();
    return host.isNotEmpty ? host : '本机';
  }

  @override
  Widget build(BuildContext context) => AnimatedBuilder(
      animation: model,
      builder: (context, _) {
        final p = DeskPalette.of(context);
        return Container(
            color: p.background,
            child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Container(
                      padding: const EdgeInsets.fromLTRB(24, 20, 24, 14),
                      decoration: BoxDecoration(
                          color: p.background,
                          border: Border(bottom: BorderSide(color: p.border))),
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
                                  padding: const EdgeInsets.only(top: 10),
                                  child: Text(model.error!,
                                      style: TextStyle(
                                          color: Theme.of(context).colorScheme.error))),
                          ])),
                  Expanded(
                      child: !model.loaded
                          ? Center(
                              child: Text('正在读取同步文件夹…',
                                  style:
                                      TextStyle(color: p.muted, fontSize: 13)))
                          : model.folders.isEmpty
                              ? Padding(
                                  padding: const EdgeInsets.all(24),
                                  child: _empty(context))
                              : ListView.builder(
                                  padding: const EdgeInsets.fromLTRB(24, 18, 24, 24),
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
            child: Container(
                padding:
                    const EdgeInsets.symmetric(horizontal: 28, vertical: 32),
                decoration: BoxDecoration(
                    color: p.surface,
                    borderRadius: BorderRadius.circular(14),
                    border: Border.all(color: p.border),
                    boxShadow: p.cardShadow),
                child: Column(mainAxisSize: MainAxisSize.min, children: [
                  DeskIconTile(Icons.create_new_folder_outlined,
                      size: 48, color: p.muted),
                  const SizedBox(height: 16),
                  Text('还没有同步文件夹',
                      style: TextStyle(
                          color: p.text,
                          fontSize: 17.5,
                          fontWeight: FontWeight.w600)),
                  const SizedBox(height: 8),
                  Text(
                      '选择一个工作目录和要同步的电脑。每台电脑都保留一份文件，重新连接后自动同步改动。',
                      textAlign: TextAlign.center,
                      style: TextStyle(
                          color: p.muted, fontSize: 13, height: 1.65)),
                  const SizedBox(height: 20),
                  FilledButton.icon(
                      key: const ValueKey('new-sync-folder-empty'),
                      onPressed: !model.loaded || model.saving
                          ? null
                          : () => _edit(context),
                      icon: const Icon(Icons.add, size: 17),
                      label: const Text('添加工作目录')),
                ]))));
  }

  Widget _folder(BuildContext context, SyncFolder folder) {
    final p = DeskPalette.of(context);
    final state = model.folderStatus(folder.id);
    final history = _history(folder);
    final self = _self(folder);
    final owner = folder.owner == model.deviceId;
    final pending = model.pendingDefinitions(folder.id);
    final synced = state.completed != null ||
        state.message.contains('已同步') ||
        state.message.contains('已完成');
    final statusColor = folder.paused
        ? p.muted
        : state.failed
            ? p.amber
            : state.busy
                ? p.accent
                : synced
                    ? p.success
                    : p.muted;
    final statusBg = folder.paused
        ? p.inset
        : state.failed
            ? p.warningSurface
            : state.busy
                ? p.accentSoft
                : synced
                    ? p.successSoft
                    : p.inset;
    final cardBorder =
        p.dark ? const Color(0xFF3C3C48) : const Color(0xFFCCCCD6);
    final headerBg =
        p.dark ? const Color(0xFF23232C) : const Color(0xFFECECF1);
    final headerDivider =
        p.dark ? const Color(0xFF343440) : const Color(0xFFDBDCE4);
    final iconTileBg = folder.paused
        ? p.surface
        : p.dark
            ? const Color(0xFF32323E)
            : p.ctaBg;
    final iconTileFg = folder.paused
        ? p.muted
        : p.dark
            ? p.text
            : p.ctaFg;
    final iconTileBorder = folder.paused
        ? Border.all(color: p.outline)
        : p.dark
            ? Border.all(color: const Color(0xFF4A4A58))
            : null;
    final innerSurface =
        p.dark ? const Color(0xFF151519) : const Color(0xFFF8F8FA);
    final innerBorder = p.border.withOpacity(p.dark ? 0.55 : 0.65);
    final footerBg =
        p.dark ? const Color(0xFF16161B) : const Color(0xFFFAFAFC);
    final headerActionHover =
        p.dark ? const Color(0xFF2F2F3A) : const Color(0xFFE0E0E8);
    final cardShadows = p.dark
        ? const [
            BoxShadow(
              color: Color(0x48000000),
              blurRadius: 16,
              offset: Offset(0, 4),
            ),
          ]
        : const [
            BoxShadow(
              color: Color(0x14000000),
              blurRadius: 16,
              offset: Offset(0, 4),
            ),
            BoxShadow(
              color: Color(0x0B000000),
              blurRadius: 3,
              offset: Offset(0, 1),
            ),
          ];
    final headerStatusBg =
        (statusBg == p.inset || statusBg == p.accentSoft) ? p.surface : statusBg;
    final remoteTargets = [
      for (final target in folder.participants)
        if (target.peer != self?.peer) target
    ];
    final compactButtonStyle = OutlinedButton.styleFrom(
      padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 7),
      minimumSize: const Size(0, 32),
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
      textStyle: Theme.of(context)
          .textTheme
          .labelLarge
          ?.copyWith(fontSize: 12, fontWeight: FontWeight.w500),
    );
    return Container(
        margin: const EdgeInsets.only(bottom: 22),
        decoration: BoxDecoration(
            color: p.surface,
            border: Border.all(color: cardBorder),
            borderRadius: BorderRadius.circular(14),
            boxShadow: cardShadows),
        child: ClipRRect(
            borderRadius: BorderRadius.circular(13),
            child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Container(
                      padding: const EdgeInsets.symmetric(
                          horizontal: 18, vertical: 13),
                      decoration: BoxDecoration(
                          color: headerBg,
                          border:
                              Border(bottom: BorderSide(color: headerDivider))),
                      child: Wrap(
                          alignment: WrapAlignment.spaceBetween,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          spacing: 12,
                          runSpacing: 8,
                          children: [
                            Row(mainAxisSize: MainAxisSize.min, children: [
                              Container(
                                  width: 40,
                                  height: 40,
                                  alignment: Alignment.center,
                                  decoration: BoxDecoration(
                                      color: iconTileBg,
                                      borderRadius: BorderRadius.circular(10),
                                      border: iconTileBorder),
                                  child: Icon(
                                      folder.paused
                                          ? Icons.folder_outlined
                                          : owner
                                              ? Icons.folder_rounded
                                              : Icons.folder_shared_rounded,
                                      size: 20,
                                      color: iconTileFg)),
                              const SizedBox(width: 12),
                              Flexible(
                                  child: Column(
                                      crossAxisAlignment:
                                          CrossAxisAlignment.start,
                                      children: [
                                    Wrap(
                                        spacing: 8,
                                        runSpacing: 4,
                                        crossAxisAlignment:
                                            WrapCrossAlignment.center,
                                        children: [
                                          Text(folder.name,
                                              overflow: TextOverflow.ellipsis,
                                              style: TextStyle(
                                                  color: p.text,
                                                  fontSize: 16.5,
                                                  fontWeight: FontWeight.w700,
                                                  letterSpacing: -0.2)),
                                          if (owner)
                                            IconButton(
                                                key: ValueKey(
                                                    'rename-sync-folder-${folder.id}'),
                                                tooltip: '重命名',
                                                hoverColor: headerActionHover,
                                                padding: EdgeInsets.zero,
                                                constraints:
                                                    const BoxConstraints
                                                        .tightFor(
                                                        width: 26, height: 26),
                                                splashRadius: 15,
                                                style: IconButton.styleFrom(
                                                  fixedSize:
                                                      const Size(26, 26),
                                                  minimumSize:
                                                      const Size(26, 26),
                                                  padding: EdgeInsets.zero,
                                                  tapTargetSize:
                                                      MaterialTapTargetSize
                                                          .shrinkWrap,
                                                  shape: RoundedRectangleBorder(
                                                      borderRadius:
                                                          BorderRadius.circular(
                                                              6)),
                                                ),
                                                onPressed: model.saving
                                                    ? null
                                                    : () => _rename(
                                                        context, folder),
                                                icon: Icon(
                                                    Icons.edit_outlined,
                                                    size: 14.5,
                                                    color: p.muted)),
                                          if (self != null)
                                            DeskStatusBadge(
                                              label: state.message,
                                              color: statusColor,
                                              backgroundColor: headerStatusBg,
                                              showDot: true,
                                              fontSize: 11.5,
                                            ),
                                        ]),
                                    const SizedBox(height: 3),
                                    Wrap(
                                        spacing: 6,
                                        runSpacing: 2,
                                        crossAxisAlignment:
                                            WrapCrossAlignment.center,
                                        children: [
                                          Text(
                                              '${folderSyncModes[folder.localMode(model.deviceId)]} · 共 ${folder.participants.length} 台电脑'
                                              '${self == null ? '' : '（含本机）'}',
                                              style: TextStyle(
                                                  color: p.muted,
                                                  fontSize: 12)),
                                          if (self != null &&
                                              state.completed != null) ...[
                                            Text('·',
                                                style: TextStyle(
                                                    color: p.muted,
                                                    fontSize: 12)),
                                            Text(
                                                '上次全部同步成功  ${_time(state.completed!)}',
                                                style: TextStyle(
                                                    color: p.muted,
                                                    fontSize: 12)),
                                          ],
                                        ]),
                                  ])),
                            ]),
                            Row(mainAxisSize: MainAxisSize.min, children: [
                              if (owner) ...[
                                IconButton(
                                    tooltip:
                                        folder.paused ? '恢复自动同步' : '暂停自动同步',
                                    hoverColor: headerActionHover,
                                    padding: EdgeInsets.zero,
                                    constraints: const BoxConstraints.tightFor(
                                        width: 32, height: 32),
                                    splashRadius: 18,
                                    style: IconButton.styleFrom(
                                      fixedSize: const Size(32, 32),
                                      shape: RoundedRectangleBorder(
                                          borderRadius:
                                              BorderRadius.circular(8)),
                                    ),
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
                                        size: 18.5)),
                                const SizedBox(width: 2),
                                IconButton(
                                    tooltip: '同步设置',
                                    hoverColor: headerActionHover,
                                    padding: EdgeInsets.zero,
                                    constraints: const BoxConstraints.tightFor(
                                        width: 32, height: 32),
                                    splashRadius: 18,
                                    style: IconButton.styleFrom(
                                      fixedSize: const Size(32, 32),
                                      shape: RoundedRectangleBorder(
                                          borderRadius:
                                              BorderRadius.circular(8)),
                                    ),
                                    onPressed: model.saving
                                        ? null
                                        : () => _edit(context, folder),
                                    icon: const Icon(Icons.tune, size: 17.5)),
                                const SizedBox(width: 2),
                                IconButton(
                                    tooltip: '移除同步文件夹（保留文件）',
                                    hoverColor: headerActionHover,
                                    padding: EdgeInsets.zero,
                                    constraints: const BoxConstraints.tightFor(
                                        width: 32, height: 32),
                                    splashRadius: 18,
                                    style: IconButton.styleFrom(
                                      fixedSize: const Size(32, 32),
                                      shape: RoundedRectangleBorder(
                                          borderRadius:
                                              BorderRadius.circular(8)),
                                    ),
                                    onPressed: model.saving
                                        ? null
                                        : () => _remove(context, folder),
                                    icon: Icon(Icons.delete_outline_rounded,
                                        size: 17.5, color: p.muted)),
                              ] else
                                DeskStatusBadge(
                                    label: '设置由创建者管理',
                                    color: p.muted,
                                    backgroundColor: p.surface),
                            ]),
                          ])),
                  Padding(
                      padding: const EdgeInsets.fromLTRB(18, 14, 18, 14),
                      child: Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            if (self == null)
                              Padding(
                                  padding: const EdgeInsets.only(bottom: 10),
                                  child: Text('本机不在该同步文件夹中',
                                      style: TextStyle(
                                          color: Theme.of(context)
                                              .colorScheme
                                              .error,
                                          fontSize: 12))),
                            if (self != null || remoteTargets.isNotEmpty)
                              Container(
                                  decoration: BoxDecoration(
                                      color: innerSurface,
                                      border: Border.all(color: innerBorder),
                                      borderRadius: BorderRadius.circular(10)),
                                  child: Column(
                                      crossAxisAlignment:
                                          CrossAxisAlignment.stretch,
                                      children: [
                                        if (self != null)
                                          _localRow(
                                              context,
                                              folder,
                                              self,
                                              state.busy,
                                              history,
                                              compactButtonStyle),
                                        for (var i = 0;
                                            i < remoteTargets.length;
                                            i++) ...[
                                          if (self != null || i > 0)
                                            Divider(
                                                height: 1,
                                                indent: 14,
                                                endIndent: 14,
                                                color: innerBorder),
                                          _target(context, folder,
                                              remoteTargets[i]),
                                        ],
                                      ])),
                            if (owner && folder.localRoots.isNotEmpty) ...[
                              const SizedBox(height: 12),
                              Text('本机镜像目录',
                                  style: TextStyle(
                                      color: p.muted,
                                      fontSize: 11.5,
                                      fontWeight: FontWeight.w600)),
                              for (final root in folder.localRoots)
                                _localMirror(context, folder, root),
                            ],
                            if (pending > 0 && !model.waitingForUpdate)
                              Padding(
                                  padding: const EdgeInsets.only(top: 10),
                                  child: Align(
                                      alignment: Alignment.centerLeft,
                                      child: DeskStatusBadge(
                                          label: '$pending 台电脑待接收共享记录',
                                          color: p.amber,
                                          backgroundColor: p.warningSurface,
                                          fontSize: 11.5))),
                          ])),
                  Container(
                      padding: const EdgeInsets.symmetric(
                          horizontal: 18, vertical: 10),
                      decoration: BoxDecoration(
                          color: footerBg,
                          border: Border(top: BorderSide(color: innerBorder))),
                      child: Row(
                          crossAxisAlignment: CrossAxisAlignment.center,
                          children: [
                            Icon(Icons.schedule_outlined,
                                size: 13.5, color: p.muted),
                            const SizedBox(width: 7),
                            Expanded(
                                child: Text(
                                    [
                                      '同步规则：文件变动时同步，空闲时每 ${_idleText(folder.interval)}检查一次',
                                      folder.deletions ? '同步删除' : '保留删除文件',
                                      if (!owner)
                                        '由 ${_hostName(folder.owner, folder)} 共享',
                                    ].join(' · '),
                                    style: TextStyle(
                                        color: p.muted, fontSize: 11.5))),
                          ])),
                ])));
  }

  Widget _localRow(
    BuildContext context,
    SyncFolder folder,
    SyncTarget self,
    bool busy,
    String? history,
    ButtonStyle compactButtonStyle,
  ) {
    final p = DeskPalette.of(context);
    final localName = _localHostName(self);
    return Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
        child: LayoutBuilder(builder: (context, constraints) {
          final left =
              Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Container(
                width: 34,
                height: 34,
                margin: const EdgeInsets.only(top: 1),
                decoration: BoxDecoration(
                    color: p.surface,
                    borderRadius: BorderRadius.circular(9),
                    border: Border.all(color: p.border)),
                alignment: Alignment.center,
                child: Icon(Icons.laptop_windows_outlined,
                    size: 17, color: p.text)),
            const SizedBox(width: 12),
            Expanded(
                child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                  Wrap(
                      spacing: 8,
                      runSpacing: 4,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: [
                        Text(localName,
                            style: TextStyle(
                                color: p.text,
                                fontSize: 13.5,
                                fontWeight: FontWeight.w600)),
                        if (localName != '本机')
                          Container(
                              padding: const EdgeInsets.symmetric(
                                  horizontal: 7, vertical: 2),
                              decoration: BoxDecoration(
                                  color: p.inset,
                                  borderRadius: BorderRadius.circular(999)),
                              child: Text('本机',
                                  style: TextStyle(
                                      color: p.muted,
                                      fontSize: 11,
                                      fontWeight: FontWeight.w500))),
                        SyncVolumeSpace(root: self.root, inline: true),
                      ]),
                  const SizedBox(height: 4),
                  SelectableText(self.root,
                      style: DeskTokens.mono
                          .copyWith(color: p.muted, fontSize: 12)),
                ])),
          ]);
          final actions = Wrap(
              spacing: 8,
              runSpacing: 6,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Container(
                  height: 32,
                  decoration: BoxDecoration(
                    color: p.surface,
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(color: p.border),
                  ),
                  child: Row(mainAxisSize: MainAxisSize.min, children: [
                    IconButton(
                        tooltip: '同步排除规则',
                        padding: EdgeInsets.zero,
                        constraints: const BoxConstraints.tightFor(
                            width: 30, height: 30),
                        splashRadius: 15,
                        icon: Icon(Icons.filter_list, size: 16, color: p.muted),
                        onPressed: () => _change(
                            context, () => editSyncRules(context, self.root))),
                    Container(width: 1, height: 16, color: p.border),
                    IconButton(
                        tooltip: '查看冲突副本',
                        padding: EdgeInsets.zero,
                        constraints: const BoxConstraints.tightFor(
                            width: 30, height: 30),
                        splashRadius: 15,
                        icon: Icon(Icons.compare_arrows,
                            size: 16, color: p.muted),
                        onPressed: () => _change(context,
                            () => showSyncConflicts(context, self.root))),
                  ]),
                ),
                OutlinedButton.icon(
                    style: compactButtonStyle,
                    onPressed: model.saving || folder.paused || busy
                        ? null
                        : () => model.syncNow(folder.id),
                    icon: const Icon(Icons.sync, size: 15),
                    label: const Text('立即同步')),
                OutlinedButton.icon(
                    key: ValueKey('open-sync-folder-${folder.id}'),
                    style: compactButtonStyle,
                    onPressed: () =>
                        _change(context, () => openFolder(self.root)),
                    icon: const Icon(Icons.folder_open, size: 15),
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
              ]);
          if (constraints.maxWidth < 640) {
            return Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  left,
                  const SizedBox(height: 8),
                  Padding(
                      padding: const EdgeInsets.only(left: 46), child: actions),
                ]);
          }
          return Row(
              crossAxisAlignment: CrossAxisAlignment.center,
              children: [
                Expanded(child: left),
                const SizedBox(width: 14),
                actions,
              ]);
        }));
  }

  Widget _localMirror(BuildContext context, SyncFolder folder, String root) {
    final p = DeskPalette.of(context);
    final status = model.targetStatus(folder.id, folder.localPairKey(root));
    return Container(
        margin: const EdgeInsets.only(top: 6),
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
        decoration: BoxDecoration(
            color: p.dark ? const Color(0xFF151519) : const Color(0xFFF8F8FA),
            border: Border.all(
                color: p.border.withOpacity(p.dark ? 0.55 : 0.65)),
            borderRadius: BorderRadius.circular(9)),
        child: Row(children: [
          const DeskIconTile(Icons.sync_alt, size: 30),
          const SizedBox(width: 10),
          Expanded(
              child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                SelectableText(root,
                    style: DeskTokens.mono.copyWith(color: p.text, fontSize: 13)),
                const SizedBox(height: 2),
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
        : status.outcome == FolderPairOutcome.synced
            ? p.success
            : status.busy
                ? p.accent
                : p.muted;
    final onlineColor = host?.online == true || (host?.standbyTransport.isNotEmpty ?? false)
        ? p.success
        : host?.online == false
            ? (p.dark ? const Color(0xFF64748B) : const Color(0xFF94A3B8))
            : p.amber;
    final actionStyle = OutlinedButton.styleFrom(
      padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 7),
      minimumSize: const Size(0, 32),
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
      textStyle: Theme.of(context)
          .textTheme
          .labelLarge
          ?.copyWith(fontSize: 12, fontWeight: FontWeight.w500),
    );
    final peerActions = <Widget>[
      if (authReason != null && onVerifySyncAccess != null)
        OutlinedButton.icon(
            key: ValueKey('verify-folder-${folder.id}-${target.peer}'),
            style: actionStyle,
            onPressed: () => _change(
                context, () => onVerifySyncAccess!(target.peer, target.root)),
            icon: const Icon(Icons.key_outlined, size: 15),
            label: const Text('验证文件访问')),
      if (openRemoteFolder != null)
        OutlinedButton.icon(
            style: actionStyle,
            onPressed: () => _change(
                context, () => openRemoteFolder!(target.peer, target.root)),
            icon: const Icon(Icons.folder_open_outlined, size: 15),
            label: const Text('浏览远端目录')),
    ];
    return Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
        child: LayoutBuilder(builder: (context, constraints) {
          final info = Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Container(
                    width: 34,
                    height: 34,
                    margin: const EdgeInsets.only(top: 1),
                    decoration: BoxDecoration(
                        color: p.surface,
                        borderRadius: BorderRadius.circular(9),
                        border: Border.all(color: p.border)),
                    child: Stack(alignment: Alignment.center, children: [
                      Icon(Icons.computer_outlined, size: 17, color: p.text),
                      Positioned(
                          right: 3,
                          bottom: 3,
                          child: Container(
                              width: 7,
                              height: 7,
                              decoration: BoxDecoration(
                                  color: onlineColor,
                                  shape: BoxShape.circle,
                                  border: Border.all(
                                      color: p.surface, width: 1.2)))),
                    ])),
                const SizedBox(width: 12),
                Expanded(
                    child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                      Wrap(
                          spacing: 8,
                          runSpacing: 4,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          children: [
                            Text(hostLabel,
                                style: TextStyle(
                                    color: p.text,
                                    fontSize: 13.5,
                                    fontWeight: FontWeight.w600)),
                            Container(
                                padding: const EdgeInsets.symmetric(
                                    horizontal: 7, vertical: 2),
                                decoration: BoxDecoration(
                                    color: p.inset,
                                    borderRadius: BorderRadius.circular(999)),
                                child: Text(host?.status ?? '在线状态未知',
                                    style: TextStyle(
                                        color: p.muted, fontSize: 11))),
                            Text('·',
                                style: TextStyle(color: p.muted, fontSize: 12)),
                            Text(message,
                                style: TextStyle(
                                    color: color,
                                    fontSize: 12,
                                    fontWeight: FontWeight.w500)),
                            if (direct && status.completed != null)
                              Text('上次成功  ${_time(status.completed!)}',
                                  style: TextStyle(
                                      color: p.muted, fontSize: 11.5)),
                          ]),
                      const SizedBox(height: 4),
                      SelectableText(target.root,
                          style: DeskTokens.mono
                              .copyWith(color: p.muted, fontSize: 12)),
                      if (!model.waitingForUpdate && !offline && status.definitionError != null)
                        Padding(
                            padding: const EdgeInsets.only(top: 6),
                            child: Text('共享记录未送达，将自动重试\n${status.definitionError}',
                                style: TextStyle(color: p.amber, fontSize: 12))),
                      if (status.busy &&
                          (status.totalBytes == null || status.totalBytes! > 0))
                        Padding(
                            padding: const EdgeInsets.only(top: 8),
                            child: TransferProgressBar(
                                finished: status.stagedBytes,
                                total: status.totalBytes,
                                label: '已同步（含复用）')),
                      if (status.busy)
                        Padding(
                            padding: const EdgeInsets.only(top: 6),
                            child: Wrap(spacing: 14, children: [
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
                            ]))
                      else if (status.averageBps != null)
                        Padding(
                            padding: const EdgeInsets.only(top: 4),
                            child: Text(
                                '本轮平均 ${readableFileSize(status.averageBps!.toDouble())}/s',
                                style: DeskTokens.mono.copyWith(
                                    color: p.muted, fontSize: 11.5))),
                    ])),
              ]);
          if (peerActions.isEmpty) return info;
          final buttons = Wrap(
              spacing: 8,
              runSpacing: 6,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: peerActions);
          if (constraints.maxWidth < 600) {
            return Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  info,
                  const SizedBox(height: 8),
                  Padding(
                      padding: const EdgeInsets.only(left: 46), child: buttons),
                ]);
          }
          return Row(
              crossAxisAlignment: CrossAxisAlignment.center,
              children: [
                Expanded(child: info),
                const SizedBox(width: 14),
                buttons,
              ]);
        }));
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

  Future<void> _rename(BuildContext context, SyncFolder folder) async {
    final renamed = await showDialog<String>(
      context: context,
      builder: (_) => _RenameSyncFolderDialog(initialName: folder.name),
    );
    if (renamed != null && renamed != folder.name && context.mounted) {
      await _change(context, () => model.save(folder.copyWith(name: renamed)));
    }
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
class _RenameSyncFolderDialog extends StatefulWidget {
  final String initialName;
  const _RenameSyncFolderDialog({required this.initialName});

  @override
  State<_RenameSyncFolderDialog> createState() =>
      _RenameSyncFolderDialogState();
}

class _RenameSyncFolderDialogState extends State<_RenameSyncFolderDialog> {
  late final TextEditingController _controller;
  String? _error;

  @override
  void initState() {
    super.initState();
    _controller = TextEditingController(text: widget.initialName)
      ..selection = TextSelection(
          baseOffset: 0, extentOffset: widget.initialName.length);
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  void _submit() {
    final next = _controller.text.trim();
    if (next.isEmpty) {
      setState(() => _error = '名称不能为空');
      return;
    }
    Navigator.pop(context, next);
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const DeskSectionHeading(Icons.edit_outlined, '重命名同步文件夹'),
      content: SizedBox(
        width: 400,
        child: TextField(
          key: const ValueKey('rename-sync-folder-input'),
          controller: _controller,
          autofocus: true,
          onChanged: (_) {
            if (_error != null) setState(() => _error = null);
          },
          onSubmitted: (_) => _submit(),
          decoration: InputDecoration(
            labelText: '显示名称',
            hintText: '输入新的同步文件夹名称',
            errorText: _error,
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('取消'),
        ),
        FilledButton(
          key: const ValueKey('confirm-rename-sync-folder'),
          onPressed: _submit,
          child: const Text('保存'),
        ),
      ],
    );
  }
}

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
    final previousLocal = _local.text.trim();
    final value = await FilePicker.platform.getDirectoryPath(
        dialogTitle: '选择本机同步目录',
        initialDirectory: previousLocal.isEmpty ? null : previousLocal);
    if (value != null && mounted) {
      setState(() {
        final previousBase =
            previousLocal.isEmpty ? '' : path.basename(previousLocal);
        if (_name.text.trim().isNotEmpty &&
            previousBase.isNotEmpty &&
            _name.text.trim() == previousBase) {
          _name.text = path.basename(value);
        }
        _local.text = value;
      });
    }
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
              const SizedBox(height: 10),
              TextField(
                  key: const ValueKey('sync-folder-name'),
                  controller: _name,
                  decoration: const InputDecoration(
                      labelText: '显示名称（可选）',
                      hintText: '默认使用本机目录名称'),
                  onChanged: (_) => setState(() {})),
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
                                      suffixIcon: Row(mainAxisSize: MainAxisSize.min, children: [
                                        IconButton(tooltip: '浏览对方目录', icon: const Icon(Icons.folder_open),
                                            onPressed: _saving || !host.canExchange ? null : () async {
                                              final root = _roots[host.id]!;
                                              final value = await pickRemoteDirectory(context, host.id, root.text);
                                              if (mounted && value != null) setState(() => root.text = value);
                                            }),
                                        if (host.platform.isEmpty ||
                                            (host.platform.toLowerCase() == 'windows') == Platform.isWindows)
                                          TextButton(
                                              onPressed: _saving || !Directory(_local.text.trim()).isAbsolute
                                                  ? null
                                                  : () => _roots[host.id]!.text = _local.text.trim(),
                                              child: const Text('使用本机路径')),
                                      ])))),
                      ])),
              const SizedBox(height: 10),
              Align(
                  alignment: Alignment.centerLeft,
                  child: Text(
                      '使用新版的设备会同步文件和空目录。可用目录中的 .sync-ignore 排除文件。',
                      style:
                          TextStyle(color: p.muted, fontSize: 11, height: 1.5))),
              const SizedBox(height: 10),
              Container(
                decoration: BoxDecoration(
                  color: p.surfaceAlt,
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: p.border),
                ),
                clipBehavior: Clip.antiAlias,
                child: Theme(
                  data: Theme.of(context)
                      .copyWith(dividerColor: Colors.transparent),
                  child: ExpansionTile(
                      key: const ValueKey('sync-folder-options'),
                      shape: const Border(),
                      collapsedShape: const Border(),
                      tilePadding: const EdgeInsets.symmetric(
                          horizontal: 14, vertical: 2),
                      childrenPadding:
                          const EdgeInsets.fromLTRB(14, 4, 14, 12),
                      title: Text('同步选项',
                          style: TextStyle(
                              color: p.text,
                              fontSize: 13.5,
                              fontWeight: FontWeight.w600)),
                      subtitle: Text(
                          '${folderSyncModes[_mode]} · ${_deletions ? '同步删除' : '保留删除文件'}',
                          style: TextStyle(color: p.muted, fontSize: 12)),
                      children: [
                        Row(children: [
                          Expanded(
                              child: DropdownButtonFormField<String>(
                                  value: _mode,
                                  decoration: const InputDecoration(
                                      labelText: '同步方向',
                                      helperText:
                                          '方向以本机为准；每台电脑直接与其它电脑同步。'),
                                  items: folderSyncModes.entries
                                      .map((entry) => DropdownMenuItem(
                                          value: entry.key,
                                          child: Text(entry.value)))
                                      .toList(),
                                  onChanged: _saving
                                      ? null
                                      : (value) =>
                                          setState(() => _mode = value!))),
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
                        const SizedBox(height: 6),
                        CheckboxListTile(
                            contentPadding: EdgeInsets.zero,
                            title: const Text('同步删除'),
                            subtitle: const Text(
                                '在一台电脑删除已同步的文件，其他电脑也会删除对应副本。删除和覆盖前会保留旧版。'),
                            value: _deletions,
                            onChanged: _saving
                                ? null
                                : (value) => setState(
                                    () => _deletions = value ?? false)),
                      ]),
                ),
              ),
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
