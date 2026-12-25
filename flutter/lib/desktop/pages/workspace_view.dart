import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/gestures.dart' show kPrimaryButton;
import 'package:flutter/services.dart';
import '../../common/desk_tokens.dart';
import '../../common/app_branding.dart';
import '../../common/widgets/contact_avatar.dart';
import '../../models/contact_model.dart';
import '../../models/connection_path.dart';
import 'workspace_data.dart';
import '../widgets/copyable_contact_name.dart';
import '../../models/contact_groups.dart';
import 'contact_list_actions.dart';
import 'workspace_file_drop.dart';

/// The selected contact shares the conversation UI with detached windows.
class WorkspaceView extends StatefulWidget {
  static VoidCallback? openSessionsAction(BuildContext context) {
    final view = context.findAncestorStateOfType<WorkspaceViewState>();
    return view == null || view._section == 2 ? null : view._openSessions;
  }

  final List<WorkspaceHost> hosts;
  final Map<String, ContactSummary> summaries;
  final String localId;
  final Future<String>? localVersion;
  final bool localReady, refreshing;
  final String? error;
  final VoidCallback onRefresh, onSettings, onLocalAccess, onOpenReceived;
  final Widget Function(WorkspaceHost) conversationBuilder;
  final ValueChanged<String> onConnect;
  final ValueChanged<String>? onPrepareDesktop;
  final ValueChanged<WorkspaceHost> onConversation, onFavorite;
  final String? Function(String id)? syncAccessReason;
  final ValueChanged<String>? onVerifySyncAccess;
  final FutureOr<void> Function(WorkspaceHost, List<String>)? onDropFiles;
  final ContactGroups groups;
  final ValueChanged<bool>? onGrouped;
  final VoidCallback? onManageGroups;
  final void Function(WorkspaceHost, ContactListAction)? onContactAction;
  final Future<void> Function(WorkspaceHost, String)? onAssignGroup;
  final Widget syncPage;
  final Widget sessionsPage;
  final bool startOnOverview;
  final int sessionCount;
  final Widget statusFooter;
  const WorkspaceView(
      {required this.hosts,
      required this.localId,
      this.localVersion,
      required this.localReady,
      required this.onRefresh,
      required this.onConnect,
      this.onPrepareDesktop,
      required this.onConversation,
      required this.onFavorite,
      required this.onSettings,
      required this.onLocalAccess,
      required this.onOpenReceived,
      required this.conversationBuilder,
      required this.syncPage,
      required this.sessionsPage,
      this.startOnOverview = false,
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
  State<WorkspaceView> createState() => WorkspaceViewState();
}

class WorkspaceViewState extends State<WorkspaceView> {
  final _search = TextEditingController();
  final _searchFocus = FocusNode();
  String? _selected;
  bool _showCompactDetail = false;
  int _filter = 0;
  // Contacts and sync retain their state. The live map only listens while visible.
  late int _section = widget.startOnOverview ? 2 : 0;
  late final _visited = {_section};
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
      _selected =
          widget.hosts.reduce((a, b) => _compareHosts(a, b) <= 0 ? a : b).id;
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
                    color: p.surface,
                    child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          if (widget.error != null)
                            Container(
                                decoration: BoxDecoration(
                                    color: p.warningSurface,
                                    border: Border(
                                        bottom: BorderSide(
                                            color: p.amber.withOpacity(.28)))),
                                padding: const EdgeInsets.symmetric(
                                    horizontal: 16, vertical: 7),
                                child: Row(children: [
                                  Icon(Icons.info_outline_rounded,
                                      size: 15, color: p.amber),
                                  const SizedBox(width: 8),
                                  Expanded(
                                      child: Text(widget.error!,
                                          style: TextStyle(
                                              color: p.amber,
                                              fontSize: 12,
                                              fontWeight: FontWeight.w500))),
                                ])),
                          Expanded(
                              child: Row(
                                  crossAxisAlignment:
                                      CrossAxisAlignment.stretch,
                                  children: [
                                _rail(context),
                                Expanded(
                                    child: IndexedStack(
                                        index: _section,
                                        children: [
                                      for (int i = 0; i < 3; i++)
                                        TickerMode(
                                            enabled: _section == i,
                                            child: ExcludeFocus(
                                                excluding: _section != i,
                                                child: !_visited.contains(i) ||
                                                        (i == 2 &&
                                                            _section != 2)
                                                    ? const SizedBox.shrink()
                                                    : i == 0
                                                        ? _contacts(context)
                                                        : i == 1
                                                            ? widget.syncPage
                                                            : widget
                                                                .sessionsPage)),
                                    ])),
                              ])),
                          _footer(context),
                        ]))));
      }));

  void _openSessions() => setState(() => _visited.add(_section = 2));

  void revealConnection(String id) {
    setState(() {
      _visited.add(_section = 0);
      _showCompactDetail = false;
      _selected = id;
      _filter = 0;
      _search.text = id;
    });
  }

  void _focusSearch() {
    setState(() {
      _showCompactDetail = false;
      _visited.add(_section = 0);
    });
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _searchFocus.requestFocus();
    });
  }

  Widget _rail(BuildContext context) {
    final p = DeskPalette.of(context);
    final unread = widget.summaries.values.fold(0, (n, s) => n + s.badge);
    return Container(
        width: 66,
        decoration: BoxDecoration(
            color: p.railBg,
            border: Border(right: BorderSide(color: p.railDivider))),
        child: Column(children: [
          const SizedBox(
            height: 56,
            child: Center(
              child: Tooltip(
                message: nearDeskDisplayName,
                child: NearDeskBrandMark(size: 22),
              ),
            ),
          ),
          const SizedBox(height: 8),
          _railButton(context,
              key: const ValueKey('nav-sessions'),
              tooltip: '连接概览',
              icon: Icons.hub_outlined,
              active: _section == 2,
              onTap: _openSessions,
              badge: widget.sessionCount > 0
                  ? Container(
                      constraints: const BoxConstraints(minWidth: 15),
                      height: 15,
                      padding: const EdgeInsets.symmetric(horizontal: 4),
                      alignment: Alignment.center,
                      decoration: BoxDecoration(
                          color: p.danger,
                          borderRadius: BorderRadius.circular(999)),
                      child: Text('${widget.sessionCount}',
                          style: const TextStyle(
                              color: Colors.white,
                              fontSize: 9,
                              fontWeight: FontWeight.w700)))
                  : null),
          const SizedBox(height: 8),
          _railButton(context,
              key: const ValueKey('nav-hosts'),
              tooltip: '电脑',
              icon: Icons.people_alt_outlined,
              active: _section == 0,
              onTap: () => setState(() {
                    _visited.add(_section = 0);
                    _showCompactDetail = false;
                  }),
              badge: unread > 0
                  ? Container(
                      width: 7,
                      height: 7,
                      decoration: BoxDecoration(
                          color: p.danger,
                          shape: BoxShape.circle,
                          border: Border.all(color: p.railBg, width: 1.5)))
                  : null),
          const SizedBox(height: 8),
          _railButton(context,
              key: const ValueKey('nav-sync'),
              tooltip: '同步盘',
              icon: Icons.sync_alt,
              active: _section == 1,
              onTap: () => setState(() => _visited.add(_section = 1))),
          const Spacer(),
          Container(
              width: 28,
              height: 1,
              margin: const EdgeInsets.only(bottom: 12),
              color: p.railDivider),
          _railUtilityButton(context,
              key: const ValueKey('workspace-received'),
              tooltip: '打开接收目录',
              onPressed: widget.onOpenReceived,
              icon: Icons.folder_special_outlined),
          const SizedBox(height: 4),
          _railUtilityButton(context,
              tooltip: '本机访问',
              onPressed: widget.onLocalAccess,
              icon: Icons.laptop_outlined,
              liveDot: widget.localReady),
          const SizedBox(height: 4),
          _railUtilityButton(context,
              tooltip: '设置',
              onPressed: widget.onSettings,
              icon: Icons.settings_outlined),
          const SizedBox(height: 14),
        ]));
  }

  Widget _railUtilityButton(
    BuildContext context, {
    Key? key,
    required String tooltip,
    required IconData icon,
    required VoidCallback onPressed,
    bool liveDot = false,
  }) {
    final p = DeskPalette.of(context);
    return Tooltip(
      message: tooltip,
      child: Material(
        color: Colors.transparent,
        borderRadius: BorderRadius.circular(9),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          key: key,
          onTap: onPressed,
          hoverColor: p.railHover,
          borderRadius: BorderRadius.circular(9),
          child: SizedBox(
            width: 36,
            height: 36,
            child: Stack(alignment: Alignment.center, children: [
              Icon(icon, size: 19, color: p.railMuted),
              if (liveDot)
                Positioned(
                  right: 7,
                  bottom: 7,
                  child: Container(
                    width: 6,
                    height: 6,
                    decoration: BoxDecoration(
                      color: p.success,
                      shape: BoxShape.circle,
                      border: Border.all(color: p.railBg, width: 1),
                    ),
                  ),
                ),
            ]),
          ),
        ),
      ),
    );
  }

  Widget _railButton(
    BuildContext context, {
    required Key key,
    required String tooltip,
    required IconData icon,
    required bool active,
    required VoidCallback onTap,
    Widget? badge,
  }) {
    final p = DeskPalette.of(context);
    return Tooltip(
      message: tooltip,
      child: AnimatedContainer(
        duration: DeskTokens.fast,
        decoration: BoxDecoration(
          color: active ? p.railActive : Colors.transparent,
          borderRadius: BorderRadius.circular(10),
        ),
        child: Material(
          color: Colors.transparent,
          borderRadius: BorderRadius.circular(10),
          clipBehavior: Clip.antiAlias,
          child: InkWell(
            key: key,
            onTap: onTap,
            hoverColor: p.railHover,
            borderRadius: BorderRadius.circular(10),
            child: SizedBox(
              width: 38,
              height: 38,
              child: Stack(alignment: Alignment.center, children: [
                Icon(icon, color: active ? p.success : p.railMuted, size: 20),
                if (badge != null) Positioned(right: 6, top: 6, child: badge),
              ]),
            ),
          ),
        ),
      ),
    );
  }

  /// Thin macOS/Linear-style bottom status bar pairing service readiness with
  /// one-click local connection code copy.
  Widget _footer(BuildContext context) {
    final p = DeskPalette.of(context);
    return Container(
        constraints: const BoxConstraints(minHeight: 34),
        padding: const EdgeInsets.symmetric(horizontal: 12),
        decoration: BoxDecoration(
            color: p.railBg, border: Border(top: BorderSide(color: p.border))),
        child: Row(crossAxisAlignment: CrossAxisAlignment.center, children: [
          Expanded(
              child: SingleChildScrollView(
                  scrollDirection: Axis.horizontal,
                  child: DefaultTextStyle.merge(
                      style: TextStyle(color: p.muted, fontSize: 11.5),
                      child: widget.statusFooter))),
          if (widget.localId.isNotEmpty) ...[
            const SizedBox(width: 12),
            Tooltip(
                message: widget.localReady
                    ? '本机连接服务就绪 · 点击复制连接码'
                    : '本机连接服务尚未就绪 · 点击复制连接码',
                child: InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: () {
                      Clipboard.setData(ClipboardData(text: widget.localId));
                      ScaffoldMessenger.maybeOf(context)?.showSnackBar(
                          const SnackBar(
                              content: Text('已复制本机连接码'),
                              duration: Duration(seconds: 1)));
                    },
                    child: Padding(
                        padding: const EdgeInsets.symmetric(
                            horizontal: 8, vertical: 4),
                        child: Row(mainAxisSize: MainAxisSize.min, children: [
                          Container(
                              width: 6,
                              height: 6,
                              decoration: BoxDecoration(
                                  shape: BoxShape.circle,
                                  color:
                                      widget.localReady ? p.success : p.amber)),
                          const SizedBox(width: 6),
                          Text('本机',
                              style: TextStyle(
                                  color: p.muted,
                                  fontSize: 11.5,
                                  fontWeight: FontWeight.w500)),
                          const SizedBox(width: 5),
                          Text(widget.localId,
                              style: DeskTokens.mono.copyWith(
                                  color: p.text.withOpacity(.78),
                                  fontSize: 11.5,
                                  fontWeight: FontWeight.w500)),
                          const SizedBox(width: 5),
                          Icon(Icons.content_copy_rounded,
                              size: 11.5, color: p.muted),
                        ])))),
          ],
          FutureBuilder<String>(
              future: widget.localVersion,
              builder: (context, snapshot) {
                final version = snapshot.data?.trim() ?? '';
                if (version.isEmpty) return const SizedBox.shrink();
                return Padding(
                    padding: const EdgeInsets.only(left: 12),
                    child: Text('v$version',
                        style: DeskTokens.mono
                            .copyWith(color: p.muted, fontSize: 11.5)));
              }),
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
        final activeHost =
            widget.hosts.where((h) => h.id == _selected).firstOrNull;
        final query = code ?? _search.text.trim();
        final canAdd = code != null &&
            widget.localId.isNotEmpty &&
            code != widget.localId &&
            !widget.hosts.any(
                (h) => h.id == query || h.name == query || h.hostname == query);
        void submit(String text) {
          final target = contactConnectionCode(text);
          final query = target ?? text.trim();
          final matches = widget.hosts
              .where((h) => h.matches(text) || h.id == query)
              .toList();
          final exact = matches
              .where((h) =>
                  h.id == query || h.name == query || h.hostname == query)
              .toList();
          if (exact.length == 1) {
            _selectHost(exact.single);
          } else if (matches.length == 1) {
            _selectHost(matches.single);
          } else if (matches.isEmpty &&
              target != null &&
              widget.localId.isNotEmpty &&
              target != widget.localId) {
            widget.onConnect(target);
          }
        }

        if (!wide && _showCompactDetail && activeHost != null) {
          return Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Container(
                    padding:
                        const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
                    decoration: BoxDecoration(
                        color: p.surface,
                        border: Border(bottom: BorderSide(color: p.border))),
                    child: TextButton.icon(
                        onPressed: () =>
                            setState(() => _showCompactDetail = false),
                        icon: const Icon(Icons.arrow_back_rounded, size: 17),
                        label: const Text('电脑列表'))),
                Expanded(child: _preview(context, activeHost)),
              ]);
        }
        return Row(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          SizedBox(
              width: wide ? 288 : bounds.maxWidth,
              child: Container(
                  decoration: BoxDecoration(
                      color: p.background,
                      border: Border(right: BorderSide(color: p.border))),
                  child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Container(
                            height: 56,
                            padding: const EdgeInsets.fromLTRB(16, 0, 8, 0),
                            decoration: BoxDecoration(
                                border: Border(
                                    bottom: BorderSide(color: p.border))),
                            child: Row(children: [
                              Text('电脑',
                                  style: TextStyle(
                                      color: p.text,
                                      fontSize: 15.5,
                                      fontWeight: FontWeight.w600,
                                      letterSpacing: -.2)),
                              const SizedBox(width: 7),
                              Text('${widget.hosts.length}',
                                  style: DeskTokens.mono
                                      .copyWith(color: p.muted, fontSize: 12)),
                              const Spacer(),
                              IconButton(
                                  tooltip: '刷新联系人',
                                  onPressed: widget.refreshing
                                      ? null
                                      : widget.onRefresh,
                                  style: IconButton.styleFrom(
                                    fixedSize: const Size(30, 30),
                                    padding: EdgeInsets.zero,
                                    shape: RoundedRectangleBorder(
                                        borderRadius: BorderRadius.circular(7)),
                                  ),
                                  icon: Icon(Icons.refresh_rounded,
                                      size: 16.5, color: p.text)),
                              IconButton(
                                  tooltip: '添加电脑',
                                  style: IconButton.styleFrom(
                                    fixedSize: const Size(30, 30),
                                    padding: EdgeInsets.zero,
                                    shape: RoundedRectangleBorder(
                                        borderRadius: BorderRadius.circular(7)),
                                  ),
                                  icon: Icon(Icons.person_add_alt_1_outlined,
                                      size: 17, color: p.text),
                                  onPressed: () => widget.onConnect('')),
                              PopupMenuButton<String>(
                                  key: const ValueKey('contact-list-options'),
                                  tooltip: '列表显示与分组',
                                  padding: EdgeInsets.zero,
                                  icon: Icon(
                                      widget.groups.grouped
                                          ? Icons.folder_copy_outlined
                                          : Icons.view_list_outlined,
                                      size: 17,
                                      color: p.text),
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
                            padding: const EdgeInsets.fromLTRB(12, 12, 12, 8),
                            child: TextField(
                                key: const ValueKey('host-search'),
                                controller: _search,
                                onSubmitted: submit,
                                focusNode: _searchFocus,
                                onChanged: (_) => setState(() {}),
                                style: TextStyle(
                                    color: p.text, fontSize: 12.5, height: 1.3),
                                decoration: InputDecoration(
                                    hintText: '搜索名称、IP 或连接码',
                                    hintStyle: TextStyle(
                                        color: p.muted, fontSize: 12.5),
                                    prefixIcon: Icon(Icons.search_rounded,
                                        size: 16, color: p.muted),
                                    prefixIconConstraints: const BoxConstraints(
                                        minWidth: 34, minHeight: 34),
                                    suffixIcon: _search.text.isEmpty
                                        ? null
                                        : IconButton(
                                            tooltip: '清空搜索',
                                            icon: Icon(Icons.close_rounded,
                                                size: 14, color: p.muted),
                                            onPressed: () {
                                              _search.clear();
                                              setState(() {});
                                            }),
                                    filled: true,
                                    fillColor: p.surface,
                                    enabledBorder: OutlineInputBorder(
                                        borderRadius: BorderRadius.circular(9),
                                        borderSide:
                                            BorderSide(color: p.border)),
                                    focusedBorder: OutlineInputBorder(
                                        borderRadius: BorderRadius.circular(9),
                                        borderSide: BorderSide(
                                            color: p.accent, width: 1.4)),
                                    contentPadding: const EdgeInsets.symmetric(
                                        horizontal: 10, vertical: 9)))),
                        Padding(
                            padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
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
                                            horizontal: 1.5),
                                        child: InkWell(
                                            key: ValueKey('filter-${item.$1}'),
                                            onTap: () => setState(
                                                () => _filter = item.$1),
                                            borderRadius:
                                                BorderRadius.circular(7),
                                            child: AnimatedContainer(
                                                duration: DeskTokens.fast,
                                                padding:
                                                    const EdgeInsets.symmetric(
                                                        vertical: 5),
                                                alignment: Alignment.center,
                                                decoration: BoxDecoration(
                                                    color: _filter == item.$1
                                                        ? p.selected
                                                        : Colors.transparent,
                                                    borderRadius:
                                                        BorderRadius.circular(7)),
                                                child: Text(item.$2, style: TextStyle(fontSize: 12, color: _filter == item.$1 ? p.text : p.muted, fontWeight: _filter == item.$1 ? FontWeight.w600 : FontWeight.w400)))))),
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
                                                height: 1.7,
                                                fontSize: 12.5))))
                                : widget.groups.grouped
                                    ? _groupedContacts(
                                        context, hosts, activeHost?.id)
                                    : ListView.builder(
                                        padding: const EdgeInsets.only(
                                            top: 2, bottom: 10),
                                        itemCount: hosts.length,
                                        itemBuilder: (_, i) => _contact(context,
                                            hosts[i], activeHost?.id))),
                        if (canAdd)
                          Padding(
                              padding: const EdgeInsets.all(10),
                              child: OutlinedButton.icon(
                                  key: const ValueKey('quick-connect-submit'),
                                  onPressed: () => widget.onConnect(query),
                                  icon: const Icon(Icons.add, size: 16),
                                  label: const Text('添加这台电脑'))),
                      ]))),
          if (wide) Expanded(child: _preview(context, activeHost)),
        ]);
      });

  void _prepareDesktop(WorkspaceHost host) {
    if (!host.requiresVerification &&
        host.id != widget.localId &&
        host.platform == 'Windows' &&
        host.standbyTransport.isEmpty) {
      widget.onPrepareDesktop?.call(host.id);
    }
  }

  void _selectHost(WorkspaceHost host) {
    if (_selected != host.id) _prepareDesktop(host);
    setState(() {
      _selected = host.id;
      _showCompactDetail = true;
    });
  }

  Widget _drop(WorkspaceHost host, Widget child) => widget.onDropFiles == null
      ? child
      : WorkspaceFileDrop(
          key: ValueKey('drop-${host.id}'),
          name: host.name,
          verificationRequired: !host.canExchange,
          onPaths: (paths) async {
            if (host.canExchange) {
              await widget.onDropFiles!(host, paths);
            } else {
              widget.onContactAction?.call(host, ContactListAction.verify);
            }
          },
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

  Widget _groupedContacts(
      BuildContext context, List<WorkspaceHost> hosts, String? activeId) {
    final p = DeskPalette.of(context);
    final members = <String, List<WorkspaceHost>>{};
    for (final host in hosts) {
      (members[widget.groups.group(host.id)] ??= []).add(host);
    }
    final rows = <Object>[];
    for (final group in [...widget.groups.names, '']) {
      final contacts = members[group] ?? const <WorkspaceHost>[];
      if (contacts.isEmpty && (_search.text.isNotEmpty || _filter != 0)) {
        continue;
      }
      rows.add(group);
      if (!_collapsedGroups.contains(group) || _search.text.isNotEmpty) {
        rows.addAll(contacts);
      }
    }
    return ListView.builder(
        padding: const EdgeInsets.only(top: 2, bottom: 10),
        itemCount: rows.length,
        itemBuilder: (context, index) {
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
                  padding: const EdgeInsets.fromLTRB(12, 10, 12, 5),
                  child: Row(children: [
                    Icon(
                        _collapsedGroups.contains(group) && _search.text.isEmpty
                            ? Icons.chevron_right_rounded
                            : Icons.expand_more_rounded,
                        size: 15,
                        color: p.muted),
                    const SizedBox(width: 4),
                    Expanded(
                        child: Text(group.isEmpty ? '未分组' : group,
                            style: TextStyle(
                                color: p.muted,
                                fontSize: 11.5,
                                fontWeight: FontWeight.w600))),
                    Text('${members[group]?.length ?? 0}',
                        style: DeskTokens.mono
                            .copyWith(color: p.muted, fontSize: 11)),
                  ])));
        });
  }

  Widget _contact(BuildContext context, WorkspaceHost host, String? activeId) {
    final p = DeskPalette.of(context),
        note = summary(host.id),
        selected = activeId == host.id;
    final authReason = widget.syncAccessReason?.call(host.id);
    final previewText = note.latest?.preview ??
        (host.hasSavedConnection
            ? '已保存 · ${host.id}'
            : host.requiresVerification
            ? '可直接聊天 · 高级功能需验证'
            : (host.standbyTransport.isEmpty ? host.address : '双击打开会话'));
    return _drop(
        host,
        Listener(
          onPointerDown: (event) {
            // Select immediately while InkWell distinguishes a click from a double click.
            if (event.buttons == kPrimaryButton) {
              _prepareDesktop(host);
              if (_selected != host.id) setState(() => _selected = host.id);
            }
          },
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 1.5),
            child: AnimatedContainer(
              duration: DeskTokens.fast,
              decoration: BoxDecoration(
                color: selected ? p.selected : Colors.transparent,
                borderRadius: BorderRadius.circular(10),
              ),
              child: Material(
                color: Colors.transparent,
                borderRadius: BorderRadius.circular(10),
                clipBehavior: Clip.antiAlias,
                child: InkWell(
                  key: ValueKey('host-${host.id}'),
                  onTap: () => _selectHost(host),
                  // InkHighlight keeps its initial alpha until the pointer leaves.
                  hoverColor: selected ? p.selected : p.hover,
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
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(0, 10, 10, 10),
                    child: Row(
                      crossAxisAlignment: CrossAxisAlignment.center,
                      children: [
                        if (selected)
                          Container(
                            width: 4,
                            height: 28,
                            margin: const EdgeInsets.symmetric(horizontal: 3),
                            decoration: BoxDecoration(
                              color: p.accent,
                              borderRadius: BorderRadius.circular(2),
                            ),
                          )
                        else
                          const SizedBox(width: 10),
                        ContactAvatar(
                          key: ValueKey('avatar-${host.id}'),
                          host: host,
                          size: 36,
                          unread: note.badge,
                          attention: note.attention,
                        ),
                        const SizedBox(width: 10),
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              Row(children: [
                                Expanded(
                                  child: CopyableContactName(
                                    name: authReason == null
                                        ? host.name
                                        : (host.hostname.isEmpty
                                            ? '主机名未知（${host.id}）'
                                            : host.hostname),
                                    style: TextStyle(
                                      color: p.text,
                                      fontSize: 13.5,
                                      fontWeight: FontWeight.w600,
                                    ),
                                  ),
                                ),
                                if (host.hasSavedConnection)
                                  IconButton(
                                    tooltip: '编辑连接',
                                    icon: Icon(Icons.edit_outlined,
                                        size: 16, color: p.accent),
                                    padding: EdgeInsets.zero,
                                    constraints: const BoxConstraints(
                                        minWidth: 28, minHeight: 28),
                                    onPressed: () => widget.onContactAction
                                        ?.call(host, ContactListAction.editSaved),
                                  ),
                                if (authReason != null)
                                  IconButton(
                                    key: ValueKey('verify-sync-${host.id}'),
                                    tooltip: '$authReason · 验证文件访问',
                                    icon: Icon(Icons.key_outlined,
                                        size: 15, color: p.amber),
                                    padding: EdgeInsets.zero,
                                    constraints: const BoxConstraints(
                                        minWidth: 24, minHeight: 24),
                                    onPressed: widget.onVerifySyncAccess == null
                                        ? null
                                        : () =>
                                            widget.onVerifySyncAccess!(host.id),
                                  ),
                                if (host.favorite)
                                  Padding(
                                    padding: const EdgeInsets.only(left: 3),
                                    child: Icon(Icons.star_rounded,
                                        color: p.amber, size: 12.5),
                                  ),
                                if (note.latest != null)
                                  Padding(
                                    padding: const EdgeInsets.only(left: 5),
                                    child: Text(
                                      contactTime(note.latest!.time),
                                      style: TextStyle(
                                        color: p.muted,
                                        fontSize: 10.5,
                                      ),
                                    ),
                                  ),
                              ]),
                              if (host.standbyTransport.isNotEmpty) ...[
                                const SizedBox(height: 2),
                                Text(
                                  '连接就绪 · ${ConnectionPath(host.standbyTransport, direct: null).label}',
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: DeskTokens.mono
                                      .copyWith(fontSize: 11, color: p.accent),
                                ),
                              ],
                              const SizedBox(height: 2),
                              Row(children: [
                                Expanded(
                                  child: Text(
                                    previewText,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                      fontSize: 12,
                                      color: note.attention && !note.muted
                                          ? p.amber
                                          : p.muted,
                                      fontWeight: note.attention && !note.muted
                                          ? FontWeight.w500
                                          : FontWeight.w400,
                                    ),
                                  ),
                                ),
                                if (note.muted)
                                  Padding(
                                    padding: const EdgeInsets.only(left: 6),
                                    child: Icon(
                                        Icons.notifications_off_outlined,
                                        size: 12.5,
                                        color: p.muted),
                                  ),
                              ]),
                            ],
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ),
        ));
  }

  Widget _preview(BuildContext context, WorkspaceHost? host) {
    final p = DeskPalette.of(context);
    if (host == null && widget.hosts.isNotEmpty) {
      return Center(
          child: Text('选择一台电脑查看会话',
              style: TextStyle(color: p.muted, fontSize: 13)));
    }
    if (host == null) {
      return Center(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
        const NearDeskBrandMark(size: 38),
        const SizedBox(height: 18),
        Text('每一台电脑，都在邻桌。',
            style: TextStyle(
                color: p.text,
                fontSize: 20,
                fontWeight: FontWeight.w600,
                letterSpacing: -.3)),
        const SizedBox(height: 6),
        Text('一个 AI，操作多台电脑及其连接的硬件。',
            style: TextStyle(color: p.muted, fontSize: 13)),
      ]));
    }
    return widget.conversationBuilder(host);
  }
}
