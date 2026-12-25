import 'package:flutter/material.dart';
import '../../models/contact_groups.dart';
import 'workspace_data.dart';

enum ContactListAction {
  conversation,
  verify,
  editSaved,
  desktop,
  files,
  sendFiles,
  sendFolder,
  terminal,
  ssh,
  devices,
  favorite,
  permissions,
  copyId,
  copyName,
  remove
}

Future<void> showContactMenu(
    BuildContext context,
    Offset position,
    WorkspaceHost host,
    ContactGroups groups,
    void Function(ContactListAction) onAction,
    Future<void> Function(String) assign) async {
  final overlay = Overlay.of(context).context.findRenderObject()! as RenderBox;
  final point = overlay.globalToLocal(position);
  final selected = await showMenu<Object>(
      context: context,
      position: RelativeRect.fromRect(
          Rect.fromLTWH(point.dx, point.dy, 0, 0), Offset.zero & overlay.size),
      items: [
        if (host.hasSavedConnection)
          const PopupMenuItem(value: ContactListAction.editSaved, child: Text('编辑连接')),
        const PopupMenuItem(value: ContactListAction.conversation, child: Text('打开会话')),
        const PopupMenuItem(value: ContactListAction.devices,
            child: Row(children: [Icon(Icons.usb_outlined, size: 18), SizedBox(width: 12), Text('设备与日志')])),
        if (host.platform.isEmpty || host.platform.toLowerCase() == 'windows')
          const PopupMenuItem(value: ContactListAction.ssh, child: Text('SSH 终端')),
        if (host.requiresVerification)
          PopupMenuItem(
              value: ContactListAction.verify,
              child: Text(host.hasSavedConnection ? '使用保存的密码连接' : '验证并添加联系人')),
        if (host.canExchange) ...[
        for (final item in [
          (ContactListAction.desktop, Icons.desktop_windows_outlined, '远程控制'),
          (ContactListAction.files, Icons.folder_open_outlined, '浏览对方文件'),
          (ContactListAction.sendFiles, Icons.upload_file_outlined, '发送文件…'),
          (
            ContactListAction.sendFolder,
            Icons.drive_folder_upload_outlined,
            '发送文件夹…'
          ),
          (ContactListAction.terminal, Icons.terminal_outlined, '远程终端'),
        ])
          PopupMenuItem(
              value: item.$1,
              child: ListTile(
                  dense: true,
                  contentPadding: EdgeInsets.zero,
                  leading: Icon(item.$2, size: 18),
                  title: Text(item.$3))),
        const PopupMenuDivider(),
        PopupMenuItem(
            value: ContactListAction.permissions,
            child: const Text('对本机的访问权限…')),
        PopupMenuItem(
            value: ContactListAction.favorite,
            child: Text(host.favorite ? '取消收藏' : '收藏联系人')),
        ],
        const PopupMenuItem(
            value: ContactListAction.copyName, child: Text('复制名称')),
        const PopupMenuItem(
            value: ContactListAction.copyId, child: Text('复制连接码')),
        if (host.canExchange && groups.names.isNotEmpty) ...[
          const PopupMenuDivider(),
          for (final name in ['', ...groups.names])
            CheckedPopupMenuItem<Object>(
                value: name,
                checked: groups.group(host.id) == name,
                child: Text(name.isEmpty ? '移至未分组' : '移至 $name')),
        ],
        const PopupMenuDivider(),
        PopupMenuItem(
            value: ContactListAction.remove,
            child: Text('删除联系人',
                style: TextStyle(color: Theme.of(context).colorScheme.error)))
      ]);
  if (selected is ContactListAction) onAction(selected);
  if (selected is String) await assign(selected);
}

Future<void> editContactGroups(
        BuildContext context, ContactGroupsStore store) =>
    showDialog<void>(
        context: context, builder: (_) => _GroupsDialog(store: store));

class _GroupsDialog extends StatefulWidget {
  final ContactGroupsStore store;
  const _GroupsDialog({required this.store});
  @override
  State<_GroupsDialog> createState() => _GroupsDialogState();
}

class _GroupsDialogState extends State<_GroupsDialog> {
  String? error;
  bool busy = false;
  Future<void> _edit(ContactGroups Function(ContactGroups) change) async {
    setState(() {
      busy = true;
      error = null;
    });
    try {
      await widget.store.edit(change);
    } catch (e) {
      if (mounted) setState(() => error = e.toString());
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> _name([String? previous]) async {
    final controller = TextEditingController(text: previous ?? '');
    final name = await showDialog<String>(
        context: context,
        builder: (context) => AlertDialog(
                title: Text(previous == null ? '新建分组' : '重命名分组'),
                content: TextField(
                    key: const ValueKey('group-name'),
                    controller: controller,
                    autofocus: true,
                    maxLength: 40,
                    onSubmitted: (v) => Navigator.pop(context, v),
                    decoration: const InputDecoration(labelText: '分组名称')),
                actions: [
                  TextButton(
                      onPressed: () => Navigator.pop(context),
                      child: const Text('取消')),
                  FilledButton(
                      onPressed: () => Navigator.pop(context, controller.text),
                      child: const Text('保存'))
                ]));
    // The route retains its text field during its exit animation.
    await Future<void>.delayed(const Duration(milliseconds: 250));
    controller.dispose();
    if (name != null && mounted) await _edit((v) => v.rename(previous, name));
  }

  @override
  Widget build(BuildContext context) => AnimatedBuilder(
      animation: widget.store,
      builder: (context, _) => AlertDialog(
              title: const Text('联系人分组'),
              content: SizedBox(
                  width: 420,
                  child: Column(mainAxisSize: MainAxisSize.min, children: [
                    const Text('可随时切换分组和平铺；删除分组会把联系人移至“未分组”。'),
                    const SizedBox(height: 12),
                    Flexible(
                        child: ListView(shrinkWrap: true, children: [
                      for (final name in widget.store.value.names)
                        ListTile(
                            title: Text(name),
                            trailing:
                                Row(mainAxisSize: MainAxisSize.min, children: [
                              IconButton(
                                  tooltip: '重命名',
                                  onPressed: busy ? null : () => _name(name),
                                  icon: const Icon(Icons.edit_outlined,
                                      size: 18)),
                              IconButton(
                                  tooltip: '删除分组',
                                  onPressed: busy
                                      ? null
                                      : () => _edit((v) => v.remove(name)),
                                  icon: const Icon(Icons.delete_outline,
                                      size: 18))
                            ]))
                    ])),
                    if (error != null)
                      Text(error!,
                          style: TextStyle(
                              color: Theme.of(context).colorScheme.error)),
                  ])),
              actions: [
                TextButton(
                    onPressed: busy ? null : () => _name(),
                    child: const Text('新建分组')),
                FilledButton(
                    onPressed: busy ? null : () => Navigator.pop(context),
                    child: const Text('完成'))
              ]));
}
