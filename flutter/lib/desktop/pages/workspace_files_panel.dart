import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/common/widgets/transfer_progress_bar.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/quick_transfer_model.dart';
import 'package:flutter_hbb/models/received_files.dart';
import 'workspace_data.dart';
import 'workspace_preferences.dart';

/// File exchange for one conversation. Folder synchronization is managed on
/// the left rail's "同步盘" page, so it no longer appears here.
class WorkspaceFilesPanel extends StatelessWidget {
  final List<WorkspaceHost> hosts;
  final bool showDropGuide;
  const WorkspaceFilesPanel(
      {required this.hosts, this.showDropGuide = true, super.key});

  String _hostName(String id) =>
      hosts.where((host) => host.id == id).firstOrNull?.name ?? id;

  @override
  Widget build(BuildContext context) => AnimatedBuilder(
      animation: QuickTransferManager.instance,
      builder: (context, _) {
        final p = DeskPalette.of(context);
        return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Wrap(
                  alignment: WrapAlignment.spaceBetween,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  spacing: 12,
                  runSpacing: 8,
                  children: [
                    const DeskSectionHeading(Icons.swap_horiz, '文件传输',
                        subtitle: '发送记录与本机接收位置。'),
                    TextButton.icon(
                        key: const ValueKey('file-workspace-settings'),
                        onPressed: () => _settings(context),
                        icon: const Icon(Icons.tune, size: 17),
                        label: const Text('文件设置')),
                  ]),
              if (showDropGuide) ...[
                const SizedBox(height: 14),
                Text('拖到头像或会话窗口，即可发送',
                    style: TextStyle(
                        color: p.text,
                        fontSize: 17,
                        fontWeight: FontWeight.w600)),
                const SizedBox(height: 6),
                Text(
                    '从 Windows 资源管理器选中文件或文件夹，拖到对方的头像或会话窗口内。文件保存在对方“文件设置”中的接收目录，同名文件保留副本。',
                    style:
                        TextStyle(color: p.muted, fontSize: 12, height: 1.6)),
              ],
              if (QuickTransferManager.instance.items.isNotEmpty) ...[
                const SizedBox(height: 12),
                for (final item in [
                  ...QuickTransferManager.instance.items.where((item) =>
                      !item.done &&
                      hosts.any((host) => host.id == item.peer)),
                  ...QuickTransferManager.instance.items
                      .where((item) =>
                          item.done &&
                          hosts.any((host) => host.id == item.peer))
                      .take(8),
                ])
                  Padding(
                      padding: const EdgeInsets.symmetric(vertical: 6),
                      child: Row(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Icon(
                                item.failed
                                    ? Icons.error_outline
                                    : item.canceled
                                        ? Icons.cancel_outlined
                                        : item.done
                                            ? Icons.check_circle_outline
                                            : item.folder
                                                ? Icons.folder_outlined
                                                : Icons.insert_drive_file_outlined,
                                size: 18,
                                color: item.failed
                                    ? Theme.of(context).colorScheme.error
                                    : item.canceled
                                        ? p.muted
                                        : p.accent),
                            const SizedBox(width: 10),
                            Expanded(
                                child: Column(
                                    crossAxisAlignment:
                                        CrossAxisAlignment.start,
                                    children: [
                                  Text('${item.name} → ${_hostName(item.peer)}',
                                      style: TextStyle(
                                          color: p.text, fontSize: 12)),
                                  const SizedBox(height: 3),
                                  Text(item.status,
                                      style: TextStyle(
                                          color: p.muted, fontSize: 11)),
                                  if (!item.done)
                                    Padding(
                                        padding: const EdgeInsets.only(top: 5),
                                        child: TransferProgressBar(
                                            finished: item.finishedBytes,
                                            total: item.totalBytes)),
                                ])),
                            if (!item.done)
                              Row(mainAxisSize: MainAxisSize.min, children: [
                                IconButton(
                                    tooltip: item.paused ? '继续发送' : '暂停发送',
                                    onPressed: () =>
                                        QuickTransferManager.instance
                                            .togglePause(item),
                                    icon: Icon(
                                        item.paused
                                            ? Icons.play_arrow_rounded
                                            : Icons.pause_rounded,
                                        size: 18),
                                    visualDensity: VisualDensity.compact,
                                    constraints: const BoxConstraints(
                                        minWidth: 32, minHeight: 32),
                                    padding: EdgeInsets.zero),
                                IconButton(
                                    tooltip: '取消发送',
                                    onPressed: () =>
                                        QuickTransferManager.instance
                                            .cancel(item),
                                    icon: const Icon(Icons.close, size: 18),
                                    visualDensity: VisualDensity.compact,
                                    constraints: const BoxConstraints(
                                        minWidth: 32, minHeight: 32),
                                    padding: EdgeInsets.zero),
                              ]),
                          ])),
              ],
            ]);
      });

  Future<void> _settings(BuildContext context) async {
    await showDialog<void>(
        context: context, builder: (_) => const FileReceiveSettings());
  }
}

class FileReceiveSettings extends StatefulWidget {
  final bool embedded;
  const FileReceiveSettings({this.embedded = false, super.key});
  @override
  State<FileReceiveSettings> createState() => _FileReceiveSettingsState();
}

class _FileReceiveSettingsState extends State<FileReceiveSettings> {
  String? _directory, _error;
  bool _saving = false;
  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    try {
      final value = await bind.mainGetCommon(key: 'quick-inbox-directory');
      if (mounted) setState(() => _directory = value);
    } catch (e) {
      if (mounted) setState(() => _error = '$e');
    }
  }

  Future<void> _choose() async {
    final value = await FilePicker.platform.getDirectoryPath(
        dialogTitle: '选择本机默认接收目录', initialDirectory: _directory);
    if (value == null || !mounted) return;
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await bind.mainSetOption(key: 'quick-receive-directory', value: value);
      await _load();
    } catch (e) {
      if (mounted) setState(() => _error = '$e');
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  Future<void> _open() async {
    try {
      await openReceivedFilesDirectory();
    } catch (error) {
      if (mounted) setState(() => _error = error.toString());
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final body = Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
              decoration: BoxDecoration(
                  color: p.surfaceAlt,
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: p.border)),
              child: Row(children: [
                DeskIconTile(Icons.folder_special_outlined,
                    size: 36, color: p.text, backgroundColor: p.surface),
                const SizedBox(width: 12),
                Expanded(
                    child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                      Text('保存路径',
                          style: TextStyle(
                              color: p.muted,
                              fontSize: 11.5,
                              fontWeight: FontWeight.w500)),
                      const SizedBox(height: 2),
                      SelectableText(_directory ?? '读取中…',
                          style: DeskTokens.mono.copyWith(
                              color: p.text,
                              fontSize: 13.5,
                              fontWeight: FontWeight.w600)),
                    ])),
              ])),
          const SizedBox(height: 12),
          Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Padding(
                padding: const EdgeInsets.only(top: 2),
                child: Icon(Icons.info_outline, size: 15.5, color: p.muted)),
            const SizedBox(width: 8),
            Expanded(
                child: Text(
                    '别人从 Windows 资源管理器拖文件或文件夹到你的头像时，文件保存到这里；你发给对方的文件，保存到对方在同一页面设置的目录。',
                    style: TextStyle(
                        color: p.muted, fontSize: 12.5, height: 1.55))),
          ]),
          const SizedBox(height: 14),
          Wrap(spacing: 10, runSpacing: 8, children: [
            OutlinedButton.icon(
                style: OutlinedButton.styleFrom(
                    padding:
                        const EdgeInsets.symmetric(horizontal: 13, vertical: 8),
                    minimumSize: const Size(0, 34)),
                onPressed: _directory == null ? null : _open,
                icon: const Icon(Icons.folder_special_outlined, size: 16),
                label: const Text('打开接收目录')),
            OutlinedButton.icon(
                style: OutlinedButton.styleFrom(
                    padding:
                        const EdgeInsets.symmetric(horizontal: 13, vertical: 8),
                    minimumSize: const Size(0, 34)),
                onPressed: _saving ? null : _choose,
                icon: const Icon(Icons.folder_open, size: 16),
                label: Text(_saving ? '保存中…' : '更改接收目录')),
          ]),
          if (_error != null)
            Container(
                margin: const EdgeInsets.only(top: 12),
                padding:
                    const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
                decoration: BoxDecoration(
                    color: p.dangerSoft,
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(color: p.danger.withOpacity(.3))),
                child: Text(_error!,
                    style: TextStyle(
                        color: Theme.of(context).colorScheme.error,
                        fontSize: 12.5))),
        ]);
    if (widget.embedded) {
      return ListView(padding: const EdgeInsets.only(bottom: 24), children: [
        WorkspaceSettingsCard(title: '本机默认接收目录', children: [body]),
      ]);
    }
    return AlertDialog(
        title: const DeskSectionHeading(
            Icons.folder_open_outlined, '文件设置',
            subtitle: '管理本机默认接收位置'),
        content: SizedBox(width: 520, child: body),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(context),
              child: const Text('关闭'))
        ]);
  }
}
