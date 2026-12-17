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
                    padding: const EdgeInsets.fromLTRB(24, 18, 24, 24),
                    itemCount: sorted.length,
                    separatorBuilder: (_, __) => const SizedBox(height: 16),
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
      padding: const EdgeInsets.fromLTRB(24, 18, 24, 14),
      decoration: BoxDecoration(
          color: p.background,
          border: Border(bottom: BorderSide(color: p.border))),
      child: Wrap(alignment: WrapAlignment.spaceBetween, spacing: 16,
          runSpacing: 8, crossAxisAlignment: WrapCrossAlignment.center, children: [
        const DeskSectionHeading(Icons.sensors_outlined, '访问本机的会话',
            subtitle: '在这里确认或断开其他电脑对本机的访问。后台同步也会显示为文件传输会话。'),
        if (clients.isNotEmpty)
          DeskStatusBadge(
            label: [
              if (pending > 0) '$pending 条待确认',
              if (active > 0) '$active 条已连接',
              if (ended > 0) '$ended 条已结束',
            ].join(' · '),
            color: pending > 0
                ? p.amber
                : active > 0
                    ? p.success
                    : p.muted,
            backgroundColor: pending > 0
                ? p.warningSurface
                : active > 0
                    ? p.successSoft
                    : p.inset,
            showDot: active > 0 || pending > 0,
          ),
      ]),
    );
  }

  Widget _empty(BuildContext context) {
    final p = DeskPalette.of(context);
    return Center(
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 28, vertical: 30),
        decoration: BoxDecoration(
            color: p.surface,
            borderRadius: BorderRadius.circular(16),
            border: Border.all(color: p.border),
            boxShadow: p.cardShadow),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          DeskIconTile(Icons.desktop_access_disabled_outlined,
              size: 50, color: p.muted, backgroundColor: p.inset),
          const SizedBox(height: 14),
          Text('当前没有电脑连接本机',
              style: TextStyle(
                  color: p.text, fontSize: 15.5, fontWeight: FontWeight.w600)),
          const SizedBox(height: 6),
          Text('要访问其他电脑，请在左侧「电脑」中选择联系人。',
              textAlign: TextAlign.center,
              style: TextStyle(color: p.muted, fontSize: 12.5)),
        ]),
      ),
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
    final ended = client.disconnected;
    final borderColor = ended
        ? p.border
        : p.dark
            ? const Color(0xFF3C3C48)
            : const Color(0xFFCCCCD6);
    final shadows = ended
        ? p.subtleShadow
        : p.dark
            ? const [
                BoxShadow(
                  color: Color(0x40000000),
                  blurRadius: 14,
                  offset: Offset(0, 4),
                ),
              ]
            : const [
                BoxShadow(
                  color: Color(0x12000000),
                  blurRadius: 14,
                  offset: Offset(0, 4),
                ),
                BoxShadow(
                  color: Color(0x0A000000),
                  blurRadius: 3,
                  offset: Offset(0, 1),
                ),
              ];
    return Container(
      padding: const EdgeInsets.all(18),
      decoration: BoxDecoration(
        color: ended
            ? (p.dark ? const Color(0xFF17171C) : const Color(0xFFFAFAFC))
            : p.surface,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: borderColor),
        boxShadow: shadows,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(children: [
            Opacity(
              opacity: ended ? 0.65 : 1.0,
              child: _avatar(context, hostname.isEmpty ? name : hostname),
            ),
            const SizedBox(width: 14),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    hostname.isEmpty ? '主机名未知' : hostname,
                    style: TextStyle(
                        color: ended ? p.muted : p.text,
                        fontSize: 15.5,
                        fontWeight: FontWeight.w600),
                  ),
                  const SizedBox(height: 5),
                  Wrap(
                      spacing: 10,
                      runSpacing: 4,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: [
                    Container(
                      padding: const EdgeInsets.symmetric(
                          horizontal: 8, vertical: 2),
                      decoration: BoxDecoration(
                        color: p.navySoft,
                        borderRadius: BorderRadius.circular(6),
                      ),
                      child: Text(_typeLabel(),
                          style: TextStyle(
                              color: ended ? p.muted : p.text,
                              fontSize: 11.5,
                              fontWeight: FontWeight.w500)),
                    ),
                    SelectableText('设备 ID  $id',
                        style: DeskTokens.mono
                            .copyWith(color: p.muted, fontSize: 12)),
                    if (name.isNotEmpty &&
                        name.toLowerCase() != hostname.toLowerCase())
                      Text('对方名称  $name',
                          style: TextStyle(color: p.muted, fontSize: 12)),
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
                        color: p.dangerSoft,
                        border: Border.all(color: p.danger.withOpacity(.28)),
                        borderRadius: BorderRadius.circular(999)),
                    child: Text('${client.unreadChatMessageCount.value}',
                        style: TextStyle(
                            color: p.danger,
                            fontSize: 11,
                            fontWeight: FontWeight.w600)),
                  )
                : const SizedBox.shrink()),
            _statusChip(context),
          ]),
          if (_showsPermissions) ...[
            const SizedBox(height: 14),
            PrivilegeBoard(client: client),
          ],
          Padding(
            padding: const EdgeInsets.only(top: 14, bottom: 12),
            child: Divider(
                height: 1, color: p.border.withOpacity(p.dark ? 0.6 : 0.75)),
          ),
          Wrap(spacing: 8, runSpacing: 8, children: _actions(context)),
        ],
      ),
    );
  }

  Widget _avatar(BuildContext context, String name) {
    final p = DeskPalette.of(context);
    final bg = p.dark ? const Color(0xFF26262E) : const Color(0xFFE9E9EE);
    final fg = p.dark ? const Color(0xFFF4F4F6) : const Color(0xFF18181B);
    final borderColor =
        p.dark ? const Color(0xFF34343F) : const Color(0xFFDDDDE4);
    final fallback = Container(
      width: 40,
      height: 40,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: borderColor),
      ),
      child: Text(
        name.isEmpty ? '?' : name.characters.first.toUpperCase(),
        style: TextStyle(
            color: fg, fontSize: 16, fontWeight: FontWeight.w600),
      ),
    );
    return buildAvatarWidget(
          avatar: client.avatar,
          size: 40,
          borderRadius: 10,
          fallback: fallback,
        ) ??
        fallback;
  }

  Widget _statusChip(BuildContext context) {
    final p = DeskPalette.of(context);
    final (label, color, bg) = client.disconnected
        ? ('已结束', p.muted, p.inset)
        : !client.authorized
            ? ('等待确认', p.amber, p.warningSurface)
            : ('已连接', p.success, p.successSoft);
    return DeskStatusBadge(
      label: label,
      color: color,
      backgroundColor: bg,
      showDot: !client.disconnected,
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
        ? p.ctaBg
        : danger
            ? p.dangerSoft
            : p.surface;
    final foreground = primary ? p.ctaFg : (danger ? p.danger : p.text);
    final borderColor = primary
        ? Colors.transparent
        : danger
            ? p.danger.withOpacity(.28)
            : p.outline;
    return SizedBox(
      height: 32,
      child: TextButton(
        onPressed: onPressed,
        style: TextButton.styleFrom(
          backgroundColor: background,
          foregroundColor: foreground,
          padding: const EdgeInsets.symmetric(horizontal: 13),
          side: primary ? BorderSide.none : BorderSide(color: borderColor),
          shape:
              RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
        ),
        child: Text(label,
            style:
                const TextStyle(fontSize: 12.5, fontWeight: FontWeight.w600)),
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
