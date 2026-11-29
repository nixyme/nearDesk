import 'package:flutter/material.dart';
import 'package:flutter/gestures.dart' show kPrimaryButton;
import 'package:flutter/services.dart';
import '../../common/desk_tokens.dart';
import '../../common/app_branding.dart';
import '../../common/widgets/contact_avatar.dart';
import '../../models/contact_model.dart';
import 'workspace_data.dart';
import '../widgets/copyable_contact_name.dart';
import '../../models/contact_groups.dart';
import 'contact_list_actions.dart';
import 'workspace_file_drop.dart';

/// The selected contact shares the conversation UI with detached windows.
class WorkspaceView extends StatefulWidget {
  final List<WorkspaceHost> hosts;
  final Map<String, ContactSummary> summaries;
  final String localId;
  final bool localReady, refreshing;
  final String? error;
  final VoidCallback onRefresh, onSettings, onLocalAccess, onOpenReceived;
  final Widget Function(WorkspaceHost) conversationBuilder;
  final ValueChanged<String> onConnect;
  final ValueChanged<WorkspaceHost> onConversation, onFavorite;
  final String? Function(String id)? syncAccessReason;
  final ValueChanged<String>? onVerifySyncAccess;
  final void Function(WorkspaceHost, List<String>)? onDropFiles;
  final ContactGroups groups;
  final ValueChanged<bool>? onGrouped;
  final VoidCallback? onManageGroups;
  final void Function(WorkspaceHost, ContactListAction)? onContactAction;
  final Future<void> Function(WorkspaceHost, String)? onAssignGroup;
  final Widget syncPage;
  final Widget sessionsPage;
  final int sessionCount;
  final Widget statusFooter;
  const WorkspaceView(
      {required this.hosts,
      required this.localId,
      required this.localReady,
      required this.onRefresh,
      required this.onConnect,
      required this.onConversation,
      required this.onFavorite,
      required this.onSettings,
      required this.onLocalAccess,
      required this.onOpenReceived,
      required this.conversationBuilder,
      required this.syncPage,
      required this.sessionsPage,
      this.sessionCount = 0,
      this.syncAccessReason,
      this.onVerifySyncAccess,
      this.onDropFiles,
      this.summaries = const {},
      this.groups = const ContactGroups(),
      this.onGrouped,
      this.onManageGroups,
      this.onContactAction,
      this.onAssignGroup,
      this.statusFooter = const SizedBox.shrink(),
      this.refreshing = false,
      this.error,
      super.key});
  @override
  State<WorkspaceView> createState() => _WorkspaceViewState();
}

class _WorkspaceViewState extends State<WorkspaceView> {
  final _search = TextEditingController();
  final _searchFocus = FocusNode();
  String? _selected;
  bool _showCompactDetail = false;
  int _filter = 0;
  // 0 = the computer list, 1 = the sync page. The rail owns the switch so the
  // page itself stays stateless.
  int _section = 0;
  final _collapsedGroups = <String>{};
  ContactSummary summary(String id) =>
      widget.summaries[id] ?? const ContactSummary();

  int _compareHosts(WorkspaceHost a, WorkspaceHost b) {
    if (a.favorite != b.favorite) return a.favorite ? -1 : 1;
    final recent = (summary(b.id).latest?.timestamp ?? 0)
        .compareTo(summary(a.id).latest?.timestamp ?? 0);
    return recent != 0
        ? recent
        : a.name.toLowerCase().compareTo(b.name.toLowerCase());
  }

  void _selectInitialHost() {
    if (_selected == widget.localId) _selected = null;
    if (_selected == null && widget.hosts.isNotEmpty) {
      _selected = widget.hosts.reduce((a, b) => _compareHosts(a, b) <= 0 ? a : b).id;
    }
  }

  @override
  void initState() {
    super.initState();
    _selectInitialHost();
  }

  @override
  void didUpdateWidget(WorkspaceView oldWidget) {
    super.didUpdateWidget(oldWidget);
    _selectInitialHost();
  }

  @override
  void dispose() {
    _search.dispose();
    _searchFocus.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => Theme(
      data: DeskTokens.theme(Theme.of(context)),
      child: Builder(builder: (context) {
        final p = DeskPalette.of(context);
        return CallbackShortcuts(
            bindings: {
              const SingleActivator(LogicalKeyboardKey.keyK, control: true):
                  _focusSearch,
              const SingleActivator(LogicalKeyboardKey.keyK, meta: true):
                  _focusSearch,
            },
            child: Focus(
                autofocus: true,
                child: Material(
                    color: p.background,
                    child: Row(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          _rail(context),
                          Expanded(
                              child: Column(
                                  crossAxisAlignment:
                                      CrossAxisAlignment.stretch,
                                  children: [
                                _header(context),
                                if (_section == 0 && widget.error != null)
                                  Container(
                                      color: p.accentSoft,
                                      padding: const EdgeInsets.symmetric(
                                          horizontal: 20, vertical: 9),
                                      child: Text(widget.error!,
                                          style: TextStyle(
                                              color: p.amber, fontSize: 12))),
                                Expanded(
                                    child: _section == 1
                                        ? widget.syncPage
                                        : _section == 2
                                            ? widget.sessionsPage
                                            : _contacts(context)),
                                Container(
                                    decoration: BoxDecoration(
                                        color: p.surface,
                                        border: Border(
                                            top: BorderSide(color: p.border))),
                                    child: SingleChildScrollView(
                                        scrollDirection: Axis.horizontal,
                                        child: widget.statusFooter)),
                              ])),
                        ]))));
      }));

  void _focusSearch() {
    setState(() {
      _showCompactDetail = false;
      _section = 0;
    });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _searchFocus.requestFocus();
    });
  }

  Widget _rail(BuildContext context) {
    final unread = widget.summaries.values.fold(0, (n, s) => n + s.badge);
    return Container(
        width: 70,
        color: DeskTokens.rail,
        child: Column(children: [
          const SizedBox(height: 23),
          Container(
              width: 38,
              height: 38,
              alignment: Alignment.center,
              decoration: BoxDecoration(
                  color: DeskTokens.mint,
                  borderRadius: BorderRadius.circular(13)),
              child: const Text('N',
                  style: TextStyle(
                      fontSize: 26,
                      color: DeskTokens.rail,
                      fontWeight: FontWeight.w600))),
          const SizedBox(height: 32),
          _railButton(
              key: const ValueKey('nav-hosts'),
              tooltip: '电脑',
              icon: Icons.people_alt_outlined,
              active: _section == 0,
              onTap: _focusSearch,
              badge: unread > 0
                  ? Container(
                      width: 7,
                      height: 7,
                      decoration: const BoxDecoration(
                          color: Color(0xFFF18375), shape: BoxShape.circle))
                  : null),
          const SizedBox(height: 8),
          _railButton(
              key: const ValueKey('nav-sync'),
              tooltip: '同步盘',
              icon: Icons.sync_alt,
              active: _section == 1,
              onTap: () => setState(() => _section = 1)),
          const SizedBox(height: 8),
          _railButton(
              key: const ValueKey('nav-sessions'),
              tooltip: '访问本机的会话',
              icon: Icons.sensors_outlined,
              active: _section == 2,
              onTap: () => setState(() => _section = 2),
              badge: widget.sessionCount > 0
                  ? Container(
                      constraints: const BoxConstraints(minWidth: 14),
                      height: 14,
                      padding: const EdgeInsets.symmetric(horizontal: 3),
                      alignment: Alignment.center,
                      decoration: BoxDecoration(
                          color: const Color(0xFFF18375),
                          borderRadius: BorderRadius.circular(7)),
                      child: Text('${widget.sessionCount}',
                          style: const TextStyle(
                              color: Colors.white,
                              fontSize: 9,
                              fontWeight: FontWeight.w600)))
                  : null),
          const Spacer(),
          IconButton(
              key: const ValueKey('workspace-received'),
              tooltip: '打开接收目录',
              onPressed: widget.onOpenReceived,
              icon: const Icon(Icons.folder_special_outlined,
                  color: DeskTokens.railMuted)),
          const SizedBox(height: 7),
          IconButton(
              tooltip: '本机访问',
              onPressed: widget.onLocalAccess,
              icon: Icon(Icons.laptop_outlined,
                  color: widget.localReady
                      ? DeskTokens.mint
                      : DeskTokens.railMuted)),
          const SizedBox(height: 7),
          IconButton(
              tooltip: '设置',
              onPressed: widget.onSettings,
              icon: const Icon(Icons.settings_outlined,
                  color: DeskTokens.railMuted)),
          const SizedBox(height: 18),
        ]));
  }

  Widget _railButton(
          {required Key key,
          required String tooltip,
          required IconData icon,
          required bool active,
          required VoidCallback onTap,
          Widget? badge}) =>
      Tooltip(
          message: tooltip,
          child: Material(
              color: active ? const Color(0xFF304B44) : Colors.transparent,
              borderRadius: BorderRadius.circular(12),
              child: InkWell(
                  key: key,
                  onTap: onTap,
                  borderRadius: BorderRadius.circular(12),
                  child: SizedBox(
                      width: 48,
                      height: 48,
                      child:
                          Stack(alignment: Alignment.center, children: [
                        Icon(icon,
                            color: active
                                ? DeskTokens.mint
                                : DeskTokens.railMuted,
                            size: 23),
                        if (badge != null)
                          Positioned(right: 8, top: 7, child: badge),
                      ])))));

  Widget _header(BuildContext context) {
    final p = DeskPalette.of(context);
    return Container(
        height: 72,
        padding: const EdgeInsets.symmetric(horizontal: 24),
        decoration: BoxDecoration(
            color: p.surface,
            border: Border(bottom: BorderSide(color: p.border))),
        child: Row(children: [
          Expanded(child: Text(nearDeskDisplayName,
              maxLines: 1, overflow: TextOverflow.ellipsis,
              style: TextStyle(
                  color: p.text,
                  fontSize: 23,
                  fontWeight: FontWeight.w600,
                  letterSpacing: -.5))),
          Tooltip(
              message: widget.localReady ? '本机连接服务就绪' : '本机连接服务尚未就绪',
              child: Container(
                  width: 7,
                  height: 7,
                  decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: widget.localReady
                          ? const Color(0xFF3BA981)
                          : p.amber))),
          const SizedBox(width: 9),
          Text('本机', style: TextStyle(color: p.muted, fontSize: 12)),
          IconButton(
              tooltip: '刷新联系人',
              onPressed: widget.refreshing ? null : widget.onRefresh,
              icon: const Icon(Icons.refresh_rounded, size: 19)),
        ]));
  }

  Widget _contacts(BuildContext context) =>
      LayoutBuilder(builder: (context, bounds) {
        final p = DeskPalette.of(context), wide = bounds.maxWidth >= 760;
        final code = contactConnectionCode(_search.text);
        final hosts = widget.hosts
            .where((h) =>
                (h.matches(_search.text) || (code != null && h.id == code)) &&
                (_filter != 1 || h.online == true) &&
                (_filter != 2 || h.favorite) &&
                (_filter != 3 || summary(h.id).badge > 0))
            .toList()
          ..sort(_compareHosts);
        // Reading a conversation can remove it from the unread filter. Only
        // an explicit selection should open (and mark read) another contact.
        final activeHost = widget.hosts.where((h) => h.id == _selected).firstOrNull;
        final query = code ?? _search.text.trim();
        final canAdd = code != null && widget.localId.isNotEmpty && code != widget.localId &&
            !widget.hosts.any((h) => h.id == query || h.name == query || h.hostname == query);
        void submit() {
          final exact = hosts.where((h) => h.id == query || h.name == _search.text.trim() || h.hostname == _search.text.trim()).toList();
          if (exact.length == 1) { _selectHost(exact.single); }
          else if (hosts.length == 1) { _selectHost(hosts.single); }
          else if (canAdd && hosts.isEmpty) { widget.onConnect(query); }
        }
        if (!wide && _showCompactDetail && activeHost != null) {
          return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            TextButton.icon(onPressed: () => setState(() => _showCompactDetail = false),
                icon: const Icon(Icons.arrow_back), label: const Text('电脑列表')),
            Expanded(child: _preview(context, activeHost)),
          ]);
        }
        return Row(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          SizedBox(
              width: wide ? 308 : bounds.maxWidth,
              child: Container(
                  decoration: BoxDecoration(
                      color: p.surface,
                      border: Border(right: BorderSide(color: p.border))),
                  child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Padding(
                            padding: const EdgeInsets.fromLTRB(20, 22, 16, 14),
                            child: Row(children: [
                              Text('电脑',
                                  style: TextStyle(
                                      color: p.text,
                                      fontSize: 20,
                                      fontWeight: FontWeight.w600)),
                              const SizedBox(width: 8),
                              Text('${widget.hosts.length}',
                                  style:
                                      TextStyle(color: p.muted, fontSize: 12)),
                              const Spacer(),
                              PopupMenuButton<String>(
                                  key: const ValueKey('contact-list-options'),
                                  tooltip: '列表显示与分组',
                                  icon: Icon(
                                      widget.groups.grouped
                                          ? Icons.folder_copy_outlined
                                          : Icons.view_list_outlined,
                                      size: 18,
                                      color: p.muted),
                                  onSelected: (choice) {
                                    if (choice == 'manage') {
                                      widget.onManageGroups?.call();
                                    } else {
                                      widget.onGrouped
                                          ?.call(choice == 'groups');
                                    }
                                  },
                                  itemBuilder: (_) => [
                                        CheckedPopupMenuItem(
                                            value: 'flat',
                                            checked: !widget.groups.grouped,
                                            child: const Text('平铺列表')),
                                        CheckedPopupMenuItem(
                                            value: 'groups',
                                            checked: widget.groups.grouped,
                                            child: const Text('分组显示')),
                                        const PopupMenuDivider(),
                                        const PopupMenuItem(
                                            value: 'manage',
                                            child: Text('管理分组…')),
                                      ]),
                            ])),
                        Padding(
                            padding: const EdgeInsets.symmetric(horizontal: 16),
                            child: TextField(
                                key: const ValueKey('host-search'),
                                controller: _search,
                                onSubmitted: (_) => submit(),
                                focusNode: _searchFocus,
                                onChanged: (_) => setState(() {}),
                                style: const TextStyle(fontSize: 12),
                                decoration: InputDecoration(
                                    hintText: '搜索名称、IP 或连接码',
                                    prefixIcon:
                                        const Icon(Icons.search, size: 18),
                                    filled: true,
                                    fillColor: p.inset,
                                    contentPadding: const EdgeInsets.symmetric(
                                        horizontal: 12, vertical: 13)))),
                        Padding(
                            padding: const EdgeInsets.fromLTRB(12, 14, 12, 10),
                            child: Row(children: [
                              for (final item in [
                                (0, '全部'),
                                (1, '在线'),
                                (2, '收藏'),
                                (3, '未读')
                              ])
                                Expanded(
                                    child: Padding(
                                        padding: const EdgeInsets.symmetric(
                                            horizontal: 2),
                                        child: InkWell(
                                            key: ValueKey('filter-${item.$1}'),
                                            onTap: () => setState(
                                                () => _filter = item.$1),
                                            borderRadius:
                                                BorderRadius.circular(7),
                                            child: Container(
                                                padding:
                                                    const EdgeInsets.symmetric(
                                                        vertical: 8),
                                                alignment: Alignment.center,
                                                decoration: BoxDecoration(
                                                    color: _filter == item.$1
                                                        ? p.accentSoft
                                                        : Colors.transparent,
                                                    borderRadius:
                                                        BorderRadius.circular(7)),
                                                child: Text(item.$2, style: TextStyle(fontSize: 12, color: _filter == item.$1 ? p.accent : p.muted, fontWeight: _filter == item.$1 ? FontWeight.w600 : FontWeight.w400)))))),
                            ])),
                        Expanded(
                            child: hosts.isEmpty
                                ? Center(
                                    child: Padding(
                                        padding: const EdgeInsets.all(24),
                                        child: Text(
                                            widget.hosts.isEmpty
                                                ? '正在查找局域网电脑\n也可在上方输入连接码添加电脑。'
                                                : '没有匹配的电脑',
                                            textAlign: TextAlign.center,
                                            style: TextStyle(
                                                color: p.muted,
                                                height: 1.8,
                                                fontSize: 13))))
                                : widget.groups.grouped
                                    ? _groupedContacts(context, hosts, activeHost?.id)
                                    : ListView.builder(
                                        itemCount: hosts.length,
                                        itemBuilder: (_, i) =>
                                            _contact(context, hosts[i], activeHost?.id))),
                        if (canAdd) Padding(
                            padding: const EdgeInsets.all(12),
                            child: OutlinedButton.icon(key: const ValueKey('quick-connect-submit'),
                                onPressed: () => widget.onConnect(query), icon: const Icon(Icons.add),
                                label: const Text('添加这台电脑'))),
                      ]))),
          if (wide) Expanded(child: _preview(context, activeHost)),
        ]);
      });
  void _selectHost(WorkspaceHost host) => setState(() {
    _selected = host.id;
    _showCompactDetail = true;
  });

  Widget _drop(WorkspaceHost host, Widget child) => widget.onDropFiles == null || !host.canExchange
      ? child
      : WorkspaceFileDrop(
          key: ValueKey('drop-${host.id}'),
          name: host.name,
          onPaths: (paths) => widget.onDropFiles!(host, paths),
          child: child);

  Future<void> _menu(
      BuildContext context, WorkspaceHost host, Offset position) async {
    setState(() => _selected = host.id);
    await showContactMenu(context, position, host, widget.groups, (action) {
      if (action == ContactListAction.conversation) {
        widget.onConversation(host);
      } else if (action == ContactListAction.favorite) {
        widget.onFavorite(host);
      } else {
        widget.onContactAction?.call(host, action);
      }
    }, (group) async {
      await widget.onAssignGroup?.call(host, group);
    });
  }

  Widget _groupedContacts(BuildContext context, List<WorkspaceHost> hosts, String? activeId) {
    final p = DeskPalette.of(context);
    final members = <String, List<WorkspaceHost>>{};
    for (final host in hosts) {
      (members[widget.groups.group(host.id)] ??= []).add(host);
    }
    final rows = <Object>[];
    for (final group in [...widget.groups.names, '']) {
      final contacts = members[group] ?? const <WorkspaceHost>[];
      if (contacts.isEmpty && (_search.text.isNotEmpty || _filter != 0)) continue;
      rows.add(group);
      if (!_collapsedGroups.contains(group) || _search.text.isNotEmpty) {
        rows.addAll(contacts);
      }
    }
    return ListView.builder(itemCount: rows.length, itemBuilder: (context, index) {
      final row = rows[index];
      if (row is WorkspaceHost) return _contact(context, row, activeId);
      final group = row as String;
      return InkWell(
              key: ValueKey('contact-group-$group'),
              onTap: () => setState(() {
                    if (!_collapsedGroups.add(group)) {
                      _collapsedGroups.remove(group);
                    }
                  }),
              child: Padding(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
                  child: Row(children: [
                    Icon(
                        _collapsedGroups.contains(group) && _search.text.isEmpty
                            ? Icons.chevron_right
                            : Icons.expand_more,
                        size: 18,
                        color: p.muted),
                    const SizedBox(width: 6),
                    Expanded(
                        child: Text(group.isEmpty ? '未分组' : group,
                            style: TextStyle(
                                color: p.text,
                                fontSize: 12,
                                fontWeight: FontWeight.w600))),
                    Text(
                        '${members[group]?.length ?? 0}',
                        style: TextStyle(color: p.muted, fontSize: 11)),
                  ])));
    });
  }

  Widget _contact(BuildContext context, WorkspaceHost host, String? activeId) {
    final p = DeskPalette.of(context),
        note = summary(host.id),
        selected = activeId == host.id;
    final authReason = widget.syncAccessReason?.call(host.id);
    return _drop(
        host,
        Listener(
          onPointerDown: (event) {
            // Select immediately while InkWell distinguishes a click from a double click.
            if (event.buttons == kPrimaryButton && _selected != host.id) {
              setState(() => _selected = host.id);
            }
          },
          child: Material(
            color: selected ? p.accentSoft : p.surface,
            child: InkWell(
                key: ValueKey('host-${host.id}'),
                onTap: () => _selectHost(host),
                onSecondaryTapDown: (details) =>
                    _menu(context, host, details.globalPosition),
                onLongPress: () {
                  final box = context.findRenderObject()! as RenderBox;
                  _menu(
                      context,
                      host,
                      box.localToGlobal(
                          Offset(box.size.width / 2, box.size.height / 2)));
                },
                onDoubleTap: () => widget.onConversation(host),
                child: Container(
                    padding: const EdgeInsets.fromLTRB(16, 15, 14, 15),
                    decoration: BoxDecoration(
                        border: Border(
                            left: BorderSide(
                                color: selected ? p.accent : Colors.transparent,
                                width: 3))),
                    child: Row(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          ContactAvatar(
                              key: ValueKey('avatar-${host.id}'),
                              host: host,
                              unread: note.badge,
                              attention: note.attention),
                          if (host.platform.isEmpty || host.platform.toLowerCase() == 'windows')
                            TextButton(
                                key: ValueKey('ssh-${host.id}'),
                                style: TextButton.styleFrom(
                                    minimumSize: const Size(40, 36),
                                    padding: const EdgeInsets.symmetric(horizontal: 4)),
                                onPressed: widget.onContactAction == null ? null :
                                    () => widget.onContactAction!(host, ContactListAction.ssh),
                                child: const Text('SSH')),
                          const SizedBox(width: 8),
                          Expanded(
                              child: Column(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                Row(children: [
                                  Expanded(
                                      child: CopyableContactName(
                                          name: authReason == null ? host.name :
                                              (host.hostname.isEmpty ? '主机名未知（${host.id}）' : host.hostname),
                                          style: TextStyle(
                                              color: p.text,
                                              fontSize: 14,
                                              fontWeight: FontWeight.w600))),
                                  if (authReason != null)
                                    IconButton(
                                        key: ValueKey('verify-sync-${host.id}'),
                                        tooltip: '$authReason · 验证文件访问',
                                        icon: Icon(Icons.key_outlined,
                                            size: 16, color: p.amber),
                                        padding: EdgeInsets.zero,
                                        constraints: const BoxConstraints(
                                            minWidth: 32, minHeight: 28),
                                        onPressed: widget.onVerifySyncAccess == null
                                            ? null
                                            : () => widget.onVerifySyncAccess!(host.id)),
                                  if (host.favorite)
                                    Padding(
                                        padding: const EdgeInsets.only(left: 5),
                                        child: Icon(Icons.star_rounded,
                                            color: p.amber, size: 13)),
                                  if (note.latest != null)
                                    Padding(
                                        padding: const EdgeInsets.only(left: 5),
                                        child: Text(
                                            contactTime(note.latest!.time),
                                            style: TextStyle(
                                                color: p.muted, fontSize: 10))),
                                ]),
                                const SizedBox(height: 4),
                                Text(host.standbyTransport.isEmpty ? host.address :
                                        '连接就绪 · ${host.standbyTransport}',
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: DeskTokens.mono.copyWith(
                                        fontSize: 10, color: p.muted)),
                                const SizedBox(height: 5),
                                Text(note.latest?.preview ?? (host.requiresVerification
                                        ? '可直接聊天 · 高级功能需验证'
                                        : '双击打开会话'),
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                        fontSize: 11,
                                        color: note.attention && !note.muted
                                            ? p.amber
                                            : p.muted)),
                              ])),
                          if (note.muted)
                            Padding(
                                padding:
                                    const EdgeInsets.only(left: 5, top: 33),
                                child: Icon(Icons.notifications_off_outlined,
                                    size: 13, color: p.muted)),
                        ]))))));
  }

  Widget _preview(BuildContext context, WorkspaceHost? host) {
    final p = DeskPalette.of(context);
    if (host == null && widget.hosts.isNotEmpty) {
      return Center(child: Text('选择一台电脑查看会话', style: TextStyle(color: p.muted)));
    }
    if (host == null) {
      return Center(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
        Icon(Icons.forum_outlined, size: 54, color: p.accent),
        const SizedBox(height: 22),
        Text('每一台电脑，都在邻桌。',
            style: TextStyle(
                color: p.text, fontSize: 26, fontWeight: FontWeight.w600)),
        const SizedBox(height: 12),
        Text('一个 AI，操作多台电脑及其连接的硬件。',
            style: TextStyle(color: p.muted, fontSize: 13)),
      ]));
    }
    return widget.conversationBuilder(host);
  }
}
