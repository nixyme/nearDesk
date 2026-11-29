import 'package:flutter/material.dart';
// `common.dart` exports its own `Dialog`; the material dialog needs a prefix.
import 'package:flutter/material.dart' as material;
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/common/widgets/chat_page.dart';
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_hbb/models/folder_sync_model.dart' show SyncTarget;
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:get/get.dart';

import 'session_widgets.dart' show FileTransferLogPage, PrivilegeBoard;
import 'workspace_data.dart';

/// Incoming sessions on this machine, rendered in the main window.
///
/// The dedicated connection-manager window used to be started for every
/// incoming session and close itself once the list was empty. Peers and the
/// local agent reconnect on their own cadence, so that window appeared and
/// vanished repeatedly. The main process now hosts the connection-manager IPC,
/// and this view is the only session UI; the window is never opened just
/// because a connection exists.
class WorkspaceSessions extends StatelessWidget {
  final List<Client> clients;
  final List<WorkspaceHost> hosts;
  final Iterable<SyncTarget> folderPeers;
  const WorkspaceSessions({required this.clients, required this.hosts,
      this.folderPeers = const [], super.key});

  String _hostname(Client client) {
    final id = client.peerId;
    final reported = SyncTarget.validHostname(id, client.hostname);
    if (reported.isNotEmpty) return reported;
    final contact = hosts.where((h) => h.id == id).firstOrNull;
    final saved = SyncTarget.validHostname(id, contact?.hostname);
    if (saved.isNotEmpty) return saved;
    final shared = folderPeers.where((t) => t.peer == id && t.hostname.isNotEmpty);
    final first = shared.firstOrNull?.hostname ?? '';
    return shared.every((t) => t.hostname.toLowerCase() == first.toLowerCase())
        ? SyncTarget.validHostname(id, first) : '';
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final sorted = [...clients]..sort((a, b) => a.id.compareTo(b.id));
    return Container(
      color: p.background,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          _header(context),
          Expanded(
            child: sorted.isEmpty
                ? _empty(context)
                : ListView.separated(
                    padding: const EdgeInsets.fromLTRB(20, 16, 20, 20),
                    itemCount: sorted.length,
                    separatorBuilder: (_, __) => const SizedBox(height: 12),
                    itemBuilder: (context, index) {
                      final client = sorted[index];
                      return _SessionCard(key: ValueKey(client.id),
                          client: client, hostname: _hostname(client));
                    }),
          ),
        ],
      ),
    );
  }

  Widget _header(BuildContext context) {
    final p = DeskPalette.of(context);
    final ended = clients.where((c) => c.disconnected).length;
    final pending = clients.where((c) => !c.authorized && !c.disconnected).length;
    final active = clients.length - pending - ended;
    return Container(
      padding: const EdgeInsets.fromLTRB(24, 20, 24, 14),
      decoration: BoxDecoration(
          border: Border(bottom: BorderSide(color: p.border))),
      child: Wrap(alignment: WrapAlignment.spaceBetween, spacing: 16,
          runSpacing: 8, crossAxisAlignment: WrapCrossAlignment.center, children: [
        const DeskSectionHeading(Icons.sensors_outlined, '访问本机的会话',
            subtitle: '在这里确认或断开其他电脑对本机的访问。后台同步也会显示为文件传输会话。'),
        if (clients.isNotEmpty)
          Text([
            if (pending > 0) '$pending 条待确认',
            if (active > 0) '$active 条已连接',
            if (ended > 0) '$ended 条已结束',
          ].join(' · '), style: TextStyle(color: p.muted, fontSize: 12)),
      ]),
    );
  }

  Widget _empty(BuildContext context) {
    final p = DeskPalette.of(context);
    return Center(
      child: Column(mainAxisSize: MainAxisSize.min, children: [
        Icon(Icons.desktop_access_disabled_outlined,
            size: 42, color: p.outline),
        const SizedBox(height: 12),
        Text('当前没有电脑连接本机',
            style: TextStyle(color: p.text, fontSize: 15, fontWeight: FontWeight.w600)),
        const SizedBox(height: 5),
        Text('要访问其他电脑，请在左侧「电脑」中选择联系人。',
            textAlign: TextAlign.center, style: TextStyle(color: p.muted, fontSize: 12)),
      ]),
    );
  }
}

class _SessionCard extends StatelessWidget {
  final Client client;
  final String hostname;

  const _SessionCard({required this.client, required this.hostname, super.key});

  bool get _showsPermissions =>
      !client.disconnected &&
      client.type_() != ClientType.file &&
      client.type_() != ClientType.portForward &&
      client.type_() != ClientType.terminal;

  bool get _showsChatButton =>
      client.type_() == ClientType.remote ||
      client.type_() == ClientType.file ||
      client.type_() == ClientType.camera;

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final id = client.peerId.split('?').first;
    final name = client.name == client.peerId ? '' : SyncTarget.validHostname(id, client.name);
    return Container(
      padding: const EdgeInsets.all(16),
      decoration: BoxDecoration(
        color: p.surface,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: p.border),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(children: [
            _avatar(hostname.isEmpty ? name : hostname),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    hostname.isEmpty ? '主机名未知' : hostname,
                    style: TextStyle(
                        color: p.text,
                        fontSize: 15,
                        fontWeight: FontWeight.w600),
                  ),
                  const SizedBox(height: 3),
                  Wrap(spacing: 12, runSpacing: 2, children: [
                    Text(_typeLabel(), style: TextStyle(color: p.text, fontSize: 12)),
                    SelectableText('设备 ID  $id',
                        style: DeskTokens.mono.copyWith(color: p.muted, fontSize: 12)),
                    if (name.isNotEmpty && name.toLowerCase() != hostname.toLowerCase())
                      Text('对方名称  $name', style: TextStyle(color: p.muted, fontSize: 12)),
                  ]),
                ],
              ),
            ),
            const SizedBox(width: 10),
            // Unread chat/transfer events for this session; opening its chat or
            // transfer log clears the count.
            Obx(() => client.unreadChatMessageCount.value > 0
                ? Container(
                    margin: const EdgeInsets.only(right: 8),
                    padding: const EdgeInsets.symmetric(
                        horizontal: 8, vertical: 3),
                    decoration: BoxDecoration(
                        color: p.danger.withOpacity(0.14),
                        borderRadius: BorderRadius.circular(20)),
                    child: Text('${client.unreadChatMessageCount.value}',
                        style: TextStyle(color: p.danger, fontSize: 11)),
                  )
                : const SizedBox.shrink()),
            _statusChip(context),
          ]),
          if (_showsPermissions) ...[
            const SizedBox(height: 12),
            PrivilegeBoard(client: client),
          ],
          const SizedBox(height: 10),
          Wrap(spacing: 8, runSpacing: 8, children: _actions(context)),
        ],
      ),
    );
  }

  Widget _avatar(String name) {
    final fallback = Container(
      width: 44,
      height: 44,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: str2color(name.isEmpty ? client.peerId : name),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Text(
        name.isEmpty ? '?' : name.characters.first,
        style: const TextStyle(
            color: Colors.white, fontSize: 20, fontWeight: FontWeight.bold),
      ),
    );
    return buildAvatarWidget(
          avatar: client.avatar,
          size: 44,
          borderRadius: 12,
          fallback: fallback,
        ) ??
        fallback;
  }

  Widget _statusChip(BuildContext context) {
    final p = DeskPalette.of(context);
    final (label, color) = client.disconnected
        ? ('已结束', p.muted)
        : !client.authorized
            ? ('等待确认', p.amber)
            : ('已连接', p.accent);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
      decoration: BoxDecoration(
        color: color.withOpacity(0.14),
        borderRadius: BorderRadius.circular(20),
      ),
      child: Text(label, style: TextStyle(color: color, fontSize: 12)),
    );
  }

  String _typeLabel() {
    switch (client.type_()) {
      case ClientType.remote:
        return '远程桌面';
      case ClientType.file:
        return '文件传输';
      case ClientType.camera:
        return '摄像头';
      case ClientType.terminal:
        return '终端';
      case ClientType.portForward:
        return '端口转发';
    }
  }

  List<Widget> _actions(BuildContext context) {
    final p = DeskPalette.of(context);
    if (client.disconnected) {
      return [
        _button(context,
            label: '移除记录',
            onPressed: () =>
                bind.cmRemoveDisconnectedConnection(connId: client.id)),
      ];
    }
    final actions = <Widget>[];
    if (!client.authorized) {
      if (gFFI.serverModel.approveMode != 'password') {
        actions.add(_button(context,
            label: '接受',
            primary: true,
            onPressed: () => gFFI.serverModel.sendLoginResponse(client, true)));
      }
      actions.add(_button(context,
          label: '拒绝',
          danger: true,
          onPressed: () => bind.cmCloseConnection(connId: client.id)));
    } else {
      actions.add(_button(context,
          label: '断开连接',
          danger: true,
          onPressed: () => bind.cmCloseConnection(connId: client.id)));
    }
    if (client.incomingVoiceCall) {
      actions.add(_button(context,
          label: '接听通话',
          primary: true,
          onPressed: () => gFFI.serverModel.handleVoiceCall(client, true)));
      actions.add(_button(context,
          label: '拒绝通话',
          onPressed: () => gFFI.serverModel.handleVoiceCall(client, false)));
    } else if (client.inVoiceCall) {
      actions.add(_button(context,
          label: '挂断通话',
          danger: true,
          onPressed: () => bind.cmCloseVoiceCall(id: client.id)));
    }
    if (client.type_() == ClientType.file) {
      actions.add(_button(context,
          label: '传输进度', onPressed: () => _openTransfer(context)));
    }
    if (_showsChatButton) {
      actions.add(_button(context,
          label: '聊天', onPressed: () => _openChat(context)));
    }
    return actions.isEmpty
        ? [Text('无可用操作', style: TextStyle(color: p.muted, fontSize: 12))]
        : actions;
  }

  Widget _button(BuildContext context,
      {required String label,
      required VoidCallback onPressed,
      bool primary = false,
      bool danger = false}) {
    final p = DeskPalette.of(context);
    final background = primary
        ? p.accent
        : danger
            ? p.danger.withOpacity(0.12)
            : Colors.transparent;
    final foreground = primary ? p.onAccent : (danger ? p.danger : p.text);
    return SizedBox(
      height: 32,
      child: TextButton(
        onPressed: onPressed,
        style: TextButton.styleFrom(
          backgroundColor: background,
          foregroundColor: foreground,
          padding: const EdgeInsets.symmetric(horizontal: 16),
          side: primary ? BorderSide.none : BorderSide(color: p.border),
          shape:
              RoundedRectangleBorder(borderRadius: BorderRadius.circular(9)),
        ),
        child: Text(label, style: const TextStyle(fontSize: 12)),
      ),
    );
  }

  Future<void> _openTransfer(BuildContext context) async {
    client.unreadChatMessageCount.value = 0;
    gFFI.cmFileModel.updateCurrentClientId(client.id);
    await showDialog<void>(
      context: context,
      builder: (context) => material.Dialog(
        clipBehavior: Clip.antiAlias,
        child: SizedBox(
          width: 560,
          height: 520,
          child: FileTransferLogPage(),
        ),
      ),
    );
  }

  Future<void> _openChat(BuildContext context) async {
    // The chat model keys by peer, not by connection, so restoring the previous
    // key keeps whatever conversation the main window showed before untouched.
    final previous = gFFI.chatModel.currentKey;
    client.unreadChatMessageCount.value = 0;
    gFFI.chatModel.changeCurrentKey(MessageKey(client.peerId, client.id));
    await showDialog<void>(
      context: context,
      builder: (context) => material.Dialog(
        clipBehavior: Clip.antiAlias,
        child: SizedBox(
          width: 560,
          height: 600,
          child: ChatPage(
            chatModel: gFFI.chatModel,
            type: ChatPageType.desktopSession,
          ),
        ),
      ),
    );
    gFFI.chatModel.changeCurrentKey(previous);
  }
}
