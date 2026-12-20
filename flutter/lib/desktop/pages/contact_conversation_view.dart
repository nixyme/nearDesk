import 'dart:async';

import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';
import '../../common/widgets/contact_avatar.dart';
import '../../common/widgets/transfer_progress_bar.dart';
import '../../models/contact_model.dart';
import '../../models/chat_model.dart' show isChatSendKey;
import 'workspace_data.dart';
import '../widgets/copyable_contact_name.dart';
import '../widgets/contact_agent_dialog.dart';
import '../widgets/conversation_markdown.dart';
import '../widgets/conversation_thumbnail.dart';
import '../widgets/split_button.dart';
import 'workspace_file_drop.dart';

/// Actions behind the send-file arrow. The page keeps one visible "发送文件"
/// control; the related operations and the file-transfer panel live one click
/// away, matching QQ's split send button.
enum _SendFileAction { folder, manage, received, transfer }

/// Terminals behind the remote-terminal arrow, plus the management entries
/// that previously occupied their own controls in the terminal tab.
enum _TerminalAction { windows, wsl, refresh, sshOptions, hardware }

/// Same-category host options collected behind the note-and-notification
/// button, so the toolbar shows one entry per category instead of one per
/// preference pane.
enum _ConversationOption { connection, access }

/// Send types behind the composer's split send button. The main half sends the
/// typed text; the arrow covers the other things a chat send button can send.
enum _SendAction { files, folder, screenshot, clipboard }

const _fileActions = <SplitButtonAction<_SendFileAction>>[
  SplitButtonAction(
      value: _SendFileAction.folder,
      icon: Icons.drive_folder_upload_outlined,
      label: '发送文件夹'),
  SplitButtonAction(
      value: _SendFileAction.manage,
      icon: Icons.folder_open_outlined,
      label: '文件管理'),
  SplitButtonAction(
      value: _SendFileAction.received,
      icon: Icons.folder_special_outlined,
      label: '打开本机接收目录'),
  SplitButtonAction(
      value: _SendFileAction.transfer, icon: Icons.swap_horiz, label: '文件传输…'),
];

const _optionActions = <SplitButtonAction<_ConversationOption>>[
  SplitButtonAction(
      value: _ConversationOption.connection,
      icon: Icons.tune,
      label: '连接详情与登录偏好'),
  SplitButtonAction(
      value: _ConversationOption.access,
      icon: Icons.admin_panel_settings_outlined,
      label: '对本机的访问权限'),
];

const _sendActions = <SplitButtonAction<_SendAction>>[
  SplitButtonAction(
      value: _SendAction.files,
      icon: Icons.upload_file_outlined,
      label: '发送文件…'),
  SplitButtonAction(
      value: _SendAction.folder,
      icon: Icons.drive_folder_upload_outlined,
      label: '发送文件夹…'),
];

/// Uses the unified NearDesk brand theme across both embedded and detached
/// conversation windows so the entire desktop experience shares one palette.
ThemeData _conversationTheme(ThemeData base) => DeskTokens.theme(base);

class ContactConversationView extends StatefulWidget {
  final WorkspaceHost host;
  final List<ContactMessage> entries;
  final String? error;
  final bool loading, sending, embedded;
  final VoidCallback onOpenReceived, onAccess;
  final Future<void> Function(String entryId)? onOpenAttachmentFolder;
  final VoidCallback? onOpenSsh, onVerify;
  final ValueChanged<String>? onOpenTerminal;
  final Map<String, dynamic>? sshProfiles;
  final bool openingTerminal;
  final Future<void> Function(String) onSend;
  final Future<void> Function(String)? onSendMarkdown;
  final ValueChanged<bool>? onImage;
  final VoidCallback onAttachFiles,
      onAttachFolder,
      onClose,
      onMinimize,
      onMaximize;
  final void Function(WorkspaceAction) onOpen;
  final WorkspaceDropHandler onDrop;
  final void Function(String action, String entry)? onTransferControl;
  final GestureDragStartCallback? onDrag;
  final WidgetBuilder sharedBuilder,
      hardwareBuilder,
      connectionBuilder,
      settingsBuilder;
  const ContactConversationView(
      {required this.host,
      required this.entries,
      required this.onSend,
      this.onSendMarkdown,
      this.onImage,
      required this.onAttachFiles,
      required this.onAttachFolder,
      required this.onOpenReceived,
      this.onOpenAttachmentFolder,
      required this.onAccess,
      required this.onOpen,
      this.onOpenSsh,
      this.onVerify,
      this.onOpenTerminal,
      this.sshProfiles,
      this.openingTerminal = false,
      required this.onDrop,
      this.onTransferControl,
      required this.onClose,
      required this.onMinimize,
      required this.onMaximize,
      required this.sharedBuilder,
      required this.hardwareBuilder,
      required this.connectionBuilder,
      required this.settingsBuilder,
      this.onDrag,
      this.error,
      this.loading = false,
      this.sending = false,
      this.embedded = false,
      super.key});
  @override
  State<ContactConversationView> createState() =>
      _ContactConversationViewState();
}

class _ContactConversationViewState extends State<ContactConversationView> {
  final _text = TextEditingController(), _scroll = ScrollController();
  late List<ContactMessage> _timeline;
  int _newEntries = 0;
  bool _markdown = false;
  @override
  void initState() {
    super.initState();
    _timeline = contactTimeline(widget.entries);
    _scroll.addListener(_onScroll);
  }

  void _onScroll() {
    if (_newEntries > 0 && _scroll.hasClients && _scroll.offset < 60) {
      setState(() => _newEntries = 0);
    }
  }

  @override
  void didUpdateWidget(covariant ContactConversationView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (identical(oldWidget.entries, widget.entries)) return;
    _timeline = contactTimeline(widget.entries);
    if (_scroll.hasClients && _scroll.offset > 60) {
      final previous = oldWidget.entries.map((e) => e.id).toSet();
      _newEntries +=
          widget.entries.where((e) => !previous.contains(e.id)).length;
    }
  }

  @override
  void dispose() {
    _text.dispose();
    _scroll.dispose();
    super.dispose();
  }

  Future<void> _send() async {
    if (widget.sending ||
        _text.text.trim().isEmpty ||
        !_text.value.composing.isCollapsed) return;
    final original = _text.text;
    try {
      final send =
          _markdown ? widget.onSendMarkdown ?? widget.onSend : widget.onSend;
      await send(original.trim());
      if (mounted && _text.text == original) _text.clear();
    } catch (_) {
      /* The runtime displays the error; keep the draft for retry. */
    }
  }

  @override
  Widget build(BuildContext context) => Theme(
      data: _conversationTheme(Theme.of(context)),
      child: Builder(builder: (context) {
        final p = DeskPalette.of(context);
        final content = Material(
            color: p.surface,
            child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  _header(context),
                  _hints(context),
                  if (widget.host.requiresVerification)
                    Container(
                        decoration: BoxDecoration(
                            color: p.warningSurface,
                            border: Border(
                                bottom: BorderSide(
                                    color: p.amber.withOpacity(.26)))),
                        padding: const EdgeInsets.symmetric(
                            horizontal: 20, vertical: 7),
                        child: Row(children: [
                          Icon(Icons.verified_user_outlined,
                              size: 15, color: p.amber),
                          const SizedBox(width: 8),
                          Expanded(
                              child: Text('局域网文字可直接发送；文件与远控需验证。',
                                  style: TextStyle(
                                      color: p.text, fontSize: 12.5))),
                          TextButton(
                              key: const ValueKey('verify-contact'),
                              onPressed: _verify,
                              child: const Text('验证并添加联系人')),
                        ])),
                  if (widget.error != null)
                    Container(
                        padding: const EdgeInsets.symmetric(
                            horizontal: 20, vertical: 9),
                        decoration: BoxDecoration(
                            color: p.warningSurface,
                            border: Border(
                                bottom: BorderSide(
                                    color: p.amber.withOpacity(.26)))),
                        child: Row(children: [
                          Icon(Icons.error_outline_rounded,
                              size: 15, color: p.amber),
                          const SizedBox(width: 8),
                          Expanded(
                              child: SelectableText(widget.error!,
                                  style: TextStyle(
                                      color: p.amber, fontSize: 12.5))),
                        ])),
                  if (widget.loading)
                    const LinearProgressIndicator(minHeight: 2),
                  Expanded(child: _history(context)),
                  _composer(context),
                ]));
        return WorkspaceFileDrop(
            name: widget.host.name,
            verificationRequired: !widget.host.canExchange,
            onPaths: widget.host.canExchange ? widget.onDrop : (_) => _verify(),
            child: content);
      }));

  Widget _header(BuildContext context) {
    final p = DeskPalette.of(context);
    return GestureDetector(
        onPanStart: widget.onDrag,
        behavior: HitTestBehavior.opaque,
        child: Container(
            constraints: const BoxConstraints(minHeight: 56),
            padding: const EdgeInsets.fromLTRB(20, 8, 12, 8),
            decoration: BoxDecoration(
                color: p.surface,
                border: Border(bottom: BorderSide(color: p.border))),
            child: Row(children: [
              ContactAvatar(host: widget.host, size: 32),
              const SizedBox(width: 10),
              Expanded(
                  child: Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                    CopyableContactName(
                        name: widget.host.name,
                        subtle: false,
                        style: TextStyle(
                            color: p.text,
                            fontSize: 14.5,
                            fontWeight: FontWeight.w600)),
                    Text('${widget.host.status}  ·  ${widget.host.address}',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: DeskTokens.mono
                            .copyWith(color: p.muted, fontSize: 11)),
                  ])),
              _headerAction(context,
                  key: const ValueKey('conversation-desktop'),
                  icon: Icons.desktop_windows_outlined,
                  tooltip: '打开远程桌面',
                  onPressed: widget.host.canExchange
                      ? () => widget.onOpen(WorkspaceAction.desktop)
                      : _verify),
              const SizedBox(width: 2),
              SplitButton<_SendFileAction>(
                  key: const ValueKey('conversation-send-file'),
                  icon: Icons.upload_file_outlined,
                  tooltip: '发送文件',
                  menuTooltip: '更多发送方式',
                  variant: SplitButtonVariant.plain,
                  onPressed:
                      widget.host.canExchange ? widget.onAttachFiles : _verify,
                  onSelected: (action) => _selectFileAction(action,
                      allowed: widget.host.canExchange),
                  actions: _fileActions),
              const SizedBox(width: 2),
              SplitButton<_TerminalAction>(
                  key: const ValueKey('conversation-terminal'),
                  icon: Icons.terminal,
                  tooltip: '远程终端',
                  menuTooltip: '更多终端方式',
                  variant: SplitButtonVariant.plain,
                  onPressed:
                      widget.openingTerminal ? null : _openBuiltInTerminal,
                  onSelected: _selectTerminalAction,
                  actions: _terminalActions()),
              const SizedBox(width: 2),
              _headerAction(context,
                  key: const ValueKey('conversation-agent'),
                  icon: Icons.smart_toy_outlined,
                  tooltip: '用本机 AI 操作',
                  onPressed: widget.host.canExchange
                      ? () => showContactAgentDialog(context, widget.host)
                      : _verify),
              const SizedBox(width: 2),
              SplitButton<_ConversationOption>(
                  key: const ValueKey('conversation-options'),
                  icon: Icons.edit_note,
                  tooltip: '电脑备注与通知',
                  menuTooltip: '更多电脑选项',
                  variant: SplitButtonVariant.plain,
                  onPressed: () =>
                      _showPanel('电脑备注与通知', widget.settingsBuilder),
                  onSelected: _selectOptionAction,
                  actions: _optionActions),
              if (!widget.embedded) ...[
                Container(
                    width: 1,
                    height: 16,
                    margin: const EdgeInsets.symmetric(horizontal: 6),
                    color: p.border),
                _windowControl('最小化', Icons.remove, widget.onMinimize),
                _windowControl(
                    '最大化 / 还原', Icons.crop_square, widget.onMaximize),
                _windowControl('关闭会话', Icons.close, widget.onClose),
              ],
            ])));
  }

  Widget _headerAction(BuildContext context,
      {required Key key,
      required IconData icon,
      required String tooltip,
      required VoidCallback? onPressed}) {
    final p = DeskPalette.of(context);
    return IconButton(
        key: key,
        tooltip: tooltip,
        onPressed: onPressed,
        color: p.text,
        style: IconButton.styleFrom(
          hoverColor: p.hover,
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
        ),
        icon: Icon(icon, size: 18.5),
        constraints: const BoxConstraints(minWidth: 34, minHeight: 34),
        padding: EdgeInsets.zero);
  }

  Widget _windowControl(
          String tooltip, IconData icon, VoidCallback onPressed) =>
      IconButton(
          tooltip: tooltip,
          onPressed: onPressed,
          style: IconButton.styleFrom(
            shape:
                RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
          ),
          icon: Icon(icon, size: 17),
          constraints: const BoxConstraints(minWidth: 32, minHeight: 32),
          padding: EdgeInsets.zero);

  /// Thin strip under the header for the transient terminal-open state. It
  /// collapses to nothing so the chat body reaches the header in the common
  /// case, the way QQ keeps its chat body flush under the toolbar.
  Widget _hints(BuildContext context) {
    if (!widget.openingTerminal) return const SizedBox.shrink();
    return Container(
        padding: const EdgeInsets.fromLTRB(18, 6, 14, 8),
        color: DeskPalette.of(context).surface,
        child: const LinearProgressIndicator(minHeight: 2));
  }

  void _verify() {
    final verify = widget.onVerify;
    if (verify != null) {
      verify();
    } else {
      widget.onOpen(WorkspaceAction.files);
    }
  }

  /// Centered overlay for the auxiliary panels that previously occupied their
  /// own tab or hid inside the overflow menu. The page itself stays a single
  /// conversation; QQ likewise keeps its chat body and exposes its tools from
  /// the toolbar.
  Future<void> _showPanel(String title, WidgetBuilder builder) =>
      showDialog<void>(
          context: context,
          builder: (dialog) => AlertDialog(
                  scrollable: true,
                  title: Text(title),
                  content: ConstrainedBox(
                      constraints: const BoxConstraints(maxWidth: 560),
                      child: builder(dialog)),
                  actions: [
                    TextButton(
                        onPressed: () => Navigator.pop(dialog),
                        child: const Text('关闭'))
                  ]));

  void _selectFileAction(_SendFileAction action, {required bool allowed}) {
    switch (action) {
      case _SendFileAction.folder:
        if (!allowed) {
          _verify();
          return;
        }
        widget.onAttachFolder();
      case _SendFileAction.manage:
        if (!allowed) {
          _verify();
          return;
        }
        widget.onOpen(WorkspaceAction.files);
      case _SendFileAction.received:
        widget.onOpenReceived();
      case _SendFileAction.transfer:
        if (!allowed) {
          _verify();
          return;
        }
        _showPanel('文件传输', widget.sharedBuilder);
    }
  }

  void _selectOptionAction(_ConversationOption action) {
    switch (action) {
      case _ConversationOption.connection:
        if (!widget.host.canExchange) {
          _verify();
          return;
        }
        _showPanel('连接详情与登录偏好', widget.connectionBuilder);
      case _ConversationOption.access:
        widget.onAccess();
    }
  }

  void _selectSendAction(_SendAction action) {
    if (!widget.host.canExchange) {
      _verify();
      return;
    }
    switch (action) {
      case _SendAction.files:
        widget.onAttachFiles();
      case _SendAction.folder:
        widget.onAttachFolder();
      case _SendAction.screenshot:
        widget.onImage?.call(true);
      case _SendAction.clipboard:
        widget.onImage?.call(false);
    }
  }

  bool get _peerIsWindows =>
      widget.host.platform.toLowerCase() == 'windows' ||
      widget.host.platform.isEmpty;

  List<SplitButtonAction<_TerminalAction>> _terminalActions() {
    final profiles = widget.sshProfiles;
    final distro = profiles?['wsl']?['distribution'] as String? ?? '';
    final wsl = distro.isEmpty ? 'WSL 终端' : 'WSL · $distro';
    return [
      if (_peerIsWindows && (profiles == null || profiles['windows'] != null))
        const SplitButtonAction(
            value: _TerminalAction.windows,
            icon: Icons.terminal,
            label: 'Windows 终端'),
      if (_peerIsWindows && (profiles == null || profiles['wsl'] != null))
        SplitButtonAction(
            value: _TerminalAction.wsl, icon: Icons.terminal, label: wsl),
      if (_peerIsWindows && widget.host.canExchange)
        const SplitButtonAction(
            value: _TerminalAction.refresh,
            icon: Icons.refresh,
            label: '刷新对方提供的终端'),
      if (widget.onOpenSsh != null)
        const SplitButtonAction(
            value: _TerminalAction.sshOptions,
            icon: Icons.settings_ethernet,
            label: 'SSH 连接选项'),
      if (widget.host.canExchange)
        const SplitButtonAction(
            value: _TerminalAction.hardware,
            icon: Icons.memory_outlined,
            label: '硬件与调试…'),
    ];
  }

  void _openBuiltInTerminal() {
    if (!widget.host.canExchange) {
      _verify();
      return;
    }
    widget.onOpen(WorkspaceAction.terminal);
  }

  void _selectTerminalAction(_TerminalAction action) {
    final allowed = widget.host.canExchange;
    void open(String target) {
      if (!allowed) {
        _verify();
        return;
      }
      widget.onOpenTerminal?.call(target);
    }

    switch (action) {
      case _TerminalAction.windows:
        open('published-windows');
      case _TerminalAction.wsl:
        open('published-wsl');
      case _TerminalAction.refresh:
        open('list-profiles');
      case _TerminalAction.sshOptions:
        widget.onOpenSsh?.call();
      case _TerminalAction.hardware:
        if (!allowed) {
          _verify();
          return;
        }
        _showPanel('硬件与调试', widget.hardwareBuilder);
    }
  }

  Widget _history(BuildContext context) {
    final p = DeskPalette.of(context);
    if (widget.entries.isEmpty) {
      return Center(
          child: Padding(
              padding: const EdgeInsets.all(28),
              child: Column(mainAxisSize: MainAxisSize.min, children: [
                const DeskIconTile(Icons.forum_outlined, size: 54),
                const SizedBox(height: 18),
                Text('开始和 ${widget.host.name} 协作',
                    textAlign: TextAlign.center,
                    style: TextStyle(
                        color: p.text,
                        fontSize: 18,
                        fontWeight: FontWeight.w600)),
                const SizedBox(height: 10),
                Text('交流、文件和远程操作，都记录在这里。',
                    textAlign: TextAlign.center,
                    style:
                        TextStyle(color: p.muted, fontSize: 12, height: 1.7)),
              ])));
    }
    final entries = _timeline;
    return Stack(children: [
      ListView.builder(
          key: const ValueKey('conversation-history'),
          controller: _scroll,
          reverse: true,
          padding: const EdgeInsets.fromLTRB(24, 20, 24, 20),
          itemCount: entries.length,
          itemBuilder: (context, index) {
            final i = entries.length - 1 - index, e = entries[i];
            final previous = i > 0 ? entries[i - 1].time : null;
            final date = e.time;
            final newDay = previous == null ||
                date.year != previous.year ||
                date.month != previous.month ||
                date.day != previous.day;
            return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  if (newDay)
                    Padding(
                        padding: const EdgeInsets.symmetric(vertical: 16),
                        child: Row(children: [
                          Expanded(child: Divider(color: p.border)),
                          Padding(
                              padding:
                                  const EdgeInsets.symmetric(horizontal: 12),
                              child: Text(
                                  '${date.year} 年 ${date.month} 月 ${date.day} 日',
                                  style: TextStyle(
                                      color: p.muted,
                                      fontSize: 11,
                                      fontWeight: FontWeight.w500))),
                          Expanded(child: Divider(color: p.border)),
                        ])),
                  _entry(context, e),
                ]);
          }),
      if (_newEntries > 0)
        Positioned(
            right: 20,
            bottom: 12,
            child: FilledButton.tonalIcon(
                key: const ValueKey('conversation-new-entries'),
                onPressed: () {
                  _scroll.animateTo(0,
                      duration: const Duration(milliseconds: 220),
                      curve: Curves.easeOut);
                  setState(() => _newEntries = 0);
                },
                icon: const Icon(Icons.arrow_downward, size: 16),
                label: Text('$_newEntries 条新动态'))),
    ]);
  }

  Widget _entry(BuildContext context, ContactMessage e) {
    final p = DeskPalette.of(context);
    if (!e.message && !e.attachment) {
      return Padding(
          key: ValueKey('entry-${e.id}'),
          padding: const EdgeInsets.symmetric(vertical: 10),
          child: Center(
              child: Container(
                  constraints: const BoxConstraints(maxWidth: 520),
                  padding:
                      const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
                  decoration: BoxDecoration(
                      color: e.alert ? p.warningSurface : p.surfaceAlt,
                      border: Border.all(
                          color: e.alert ? p.amber.withOpacity(.35) : p.border),
                      borderRadius: BorderRadius.circular(10)),
                  child: Row(
                      mainAxisSize: MainAxisSize.min,
                      crossAxisAlignment: CrossAxisAlignment.center,
                      children: [
                        Icon(
                            e.alert
                                ? Icons.error_outline_rounded
                                : e.kind == 'sync'
                                    ? Icons.sync_rounded
                                    : e.kind == 'desktop'
                                        ? Icons.desktop_windows_outlined
                                        : Icons.info_outline_rounded,
                            size: 15,
                            color: e.alert ? p.amber : p.muted),
                        const SizedBox(width: 9),
                        Flexible(
                            child: Column(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                mainAxisSize: MainAxisSize.min,
                                children: [
                              SelectableText(e.preview,
                                  style: TextStyle(
                                      color: p.text,
                                      fontSize: 12.5,
                                      height: 1.45)),
                              const SizedBox(height: 2),
                              Text(
                                  '${contactTimelineTime(e.time)}  ·  ${e.statusLabel}',
                                  style: TextStyle(
                                      color: e.alert ? p.amber : p.muted,
                                      fontSize: 10.5)),
                            ])),
                      ]))));
    }
    final bubbleRadius = e.outgoing
        ? const BorderRadius.only(
            topLeft: Radius.circular(16),
            topRight: Radius.circular(4),
            bottomLeft: Radius.circular(16),
            bottomRight: Radius.circular(16),
          )
        : const BorderRadius.only(
            topLeft: Radius.circular(4),
            topRight: Radius.circular(16),
            bottomLeft: Radius.circular(16),
            bottomRight: Radius.circular(16),
          );
    return Padding(
        key: ValueKey('entry-${e.id}'),
        padding: const EdgeInsets.symmetric(vertical: 6),
        child: Row(
            mainAxisAlignment:
                e.outgoing ? MainAxisAlignment.end : MainAxisAlignment.start,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (!e.outgoing) ...[
                ContactAvatar(host: widget.host, size: 28),
                const SizedBox(width: 10)
              ],
              Flexible(
                  child: ConstrainedBox(
                      constraints: const BoxConstraints(maxWidth: 520),
                      child: Column(
                          crossAxisAlignment: e.outgoing
                              ? CrossAxisAlignment.end
                              : CrossAxisAlignment.start,
                          children: [
                            Container(
                                padding: const EdgeInsets.symmetric(
                                    horizontal: 14, vertical: 10),
                                decoration: BoxDecoration(
                                    color: e.outgoing
                                        ? p.accentSoft
                                        : p.surfaceAlt,
                                    border: e.outgoing
                                        ? Border.all(color: p.accentBorder)
                                        : (p.dark
                                            ? Border.all(color: p.border)
                                            : null),
                                    borderRadius: bubbleRadius),
                                child: e.attachment
                                    ? _attachment(context, e)
                                    : e.kind == 'markdown'
                                        ? ConversationMarkdown(e.text,
                                            style: TextStyle(
                                                color: p.text,
                                                fontSize: 13.5,
                                                height: 1.55))
                                        : SelectableText(e.text,
                                            style: TextStyle(
                                                color: p.text,
                                                fontSize: 13.5,
                                                height: 1.55))),
                            const SizedBox(height: 4),
                            Text(
                                '${contactTimelineTime(e.time)}  ·  ${e.statusLabel}',
                                style: TextStyle(
                                    fontSize: 10.5,
                                    color: e.alert ? p.amber : p.muted)),
                          ]))),
            ]));
  }

  Widget _attachment(BuildContext context, ContactMessage e) {
    final p = DeskPalette.of(context);
    final active = e.status == 'sending' || e.status == 'receiving';
    final openFolder = widget.onOpenAttachmentFolder;
    final canOpenFolder =
        !e.outgoing && e.status == 'received' && openFolder != null;
    final destination = e.outgoing
        ? '发往对方接收目录'
        : e.status == 'received'
            ? '已保存到本机接收目录'
            : '本机接收';
    final info = Row(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Container(
              width: 38,
              height: 40,
              alignment: Alignment.center,
              decoration: BoxDecoration(
                  color: p.surface,
                  borderRadius: BorderRadius.circular(9),
                  border: Border.all(color: p.border)),
              child: Icon(
                  e.kind == 'folder'
                      ? Icons.folder_outlined
                      : Icons.insert_drive_file_outlined,
                  color: p.text,
                  size: 19)),
          const SizedBox(width: 11),
          Flexible(
              child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                if (e.items.length == 1 &&
                    (e.status == 'received' || e.status == 'sent') &&
                    RegExp(r'\.(png|jpe?g|webp|gif)$', caseSensitive: false)
                        .hasMatch(e.items.first))
                  ConversationThumbnail(widget.host.id, e.id,
                      key: ValueKey((widget.host.id, e.id))),
                Text(e.items.isEmpty ? '文件' : e.items.join('、'),
                    maxLines: 3,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                        color: p.text,
                        fontSize: 13,
                        fontWeight: FontWeight.w600,
                        height: 1.4)),
                const SizedBox(height: 3),
                Text(
                    active || (e.kind == 'folder' && e.size <= 0)
                        ? destination
                        : '${contactSize(e.size)} · $destination',
                    style: TextStyle(color: p.muted, fontSize: 11)),
                if (active)
                  Padding(
                      padding: const EdgeInsets.only(top: 7),
                      child: TransferProgressBar(
                          finished: e.finishedBytes, total: e.size)),
              ])),
        ]);
    final clickableInfo = !canOpenFolder
        ? info
        : Semantics(
            button: true,
            label: '打开所在文件夹：${e.items.isEmpty ? '文件' : e.items.join('、')}',
            child: Tooltip(
                message: '单击或双击打开所在文件夹',
                child: GestureDetector(
                    key: ValueKey('received-attachment-${e.id}'),
                    behavior: HitTestBehavior.opaque,
                    onTap: () => openFolder!(e.id),
                    onDoubleTap: () => openFolder(e.id),
                    child: info)));
    return Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          clickableInfo,
          if (active &&
              e.outgoing &&
              e.transferStatus != null &&
              widget.onTransferControl != null)
            Padding(
                padding: const EdgeInsets.only(top: 6),
                child: Row(mainAxisSize: MainAxisSize.min, children: [
                  _transferButton(e.paused ? '继续' : '暂停',
                      e.paused ? 'resume-transfer' : 'pause-transfer', e.id),
                  const SizedBox(width: 6),
                  _transferButton('取消', 'cancel-transfer', e.id),
                ])),
          if (canOpenFolder)
            Padding(
                padding: const EdgeInsets.only(top: 7),
                child: OutlinedButton.icon(
                    key: ValueKey('open-attachment-folder-${e.id}'),
                    style: OutlinedButton.styleFrom(
                        minimumSize: Size.zero,
                        padding: const EdgeInsets.symmetric(
                            horizontal: 10, vertical: 5),
                        tapTargetSize: MaterialTapTargetSize.shrinkWrap),
                    onPressed: () => openFolder!(e.id),
                    icon: const Icon(Icons.folder_open_outlined, size: 15),
                    label: const Text('打开所在文件夹',
                        style: TextStyle(fontSize: 11.5)))),
        ]);
  }

  Widget _transferButton(String label, String action, String entry) {
    final p = DeskPalette.of(context);
    return TextButton(
        style: TextButton.styleFrom(
            minimumSize: Size.zero,
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
            backgroundColor: p.surface,
            side: BorderSide(color: p.border),
            shape:
                RoundedRectangleBorder(borderRadius: BorderRadius.circular(7)),
            tapTargetSize: MaterialTapTargetSize.shrinkWrap),
        onPressed: () => widget.onTransferControl?.call(action, entry),
        child: Text(label, style: const TextStyle(fontSize: 11.5)));
  }

  /// Floating rounded composer card inspired by Linear / Raycast / Notion.
  Widget _composer(BuildContext context) {
    final p = DeskPalette.of(context);
    return Padding(
        padding: const EdgeInsets.fromLTRB(20, 6, 20, 16),
        child: Container(
            padding: const EdgeInsets.fromLTRB(16, 12, 12, 10),
            decoration: BoxDecoration(
                color: p.surfaceElevated,
                borderRadius: BorderRadius.circular(14),
                border: Border.all(color: p.outline),
                boxShadow: p.floatingShadow),
            child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Focus(
                      canRequestFocus: false,
                      onKeyEvent: (_, event) {
                        if (!isChatSendKey(event, _text.value)) {
                          return KeyEventResult.ignored;
                        }
                        _send();
                        return KeyEventResult.handled;
                      },
                      child: TextField(
                          key: const ValueKey('conversation-composer'),
                          controller: _text,
                          minLines: 2,
                          maxLines: 4,
                          textInputAction: TextInputAction.newline,
                          style: TextStyle(
                              color: p.text, fontSize: 13.5, height: 1.55),
                          decoration: InputDecoration(
                              filled: false,
                              hintText: '发送消息，或把文件拖到这里…',
                              hintStyle:
                                  TextStyle(color: p.muted, fontSize: 13),
                              border: InputBorder.none,
                              enabledBorder: InputBorder.none,
                              focusedBorder: InputBorder.none,
                              contentPadding: EdgeInsets.zero))),
                  const SizedBox(height: 7),
                  Row(children: [
                    Icon(Icons.file_upload_outlined, size: 14, color: p.muted),
                    const SizedBox(width: 6),
                    Text('可拖入文件到会话区域，也可点击“发送文件”',
                        style: TextStyle(color: p.muted, fontSize: 11)),
                  ]),
                  const SizedBox(height: 6),
                  Row(children: [
                    SplitButton<_SendFileAction>(
                        icon: Icons.folder_outlined,
                        label: '发送文件',
                        tooltip: '发送文件',
                        menuTooltip: '更多发送方式',
                        variant: SplitButtonVariant.plain,
                        onPressed: widget.host.canExchange
                            ? widget.onAttachFiles
                            : _verify,
                        onSelected: (action) => _selectFileAction(action,
                            allowed: widget.host.canExchange),
                        actions: _fileActions),
                    if (widget.onSendMarkdown != null)
                      Padding(
                          padding: const EdgeInsets.only(left: 4),
                          child: IconButton(
                              tooltip: _markdown ? '切换为纯文本' : '使用 Markdown 格式',
                              isSelected: _markdown,
                              style: IconButton.styleFrom(
                                backgroundColor:
                                    _markdown ? p.selected : Colors.transparent,
                                foregroundColor: _markdown ? p.text : p.muted,
                                fixedSize: const Size(32, 32),
                                shape: RoundedRectangleBorder(
                                    borderRadius: BorderRadius.circular(8)),
                              ),
                              onPressed: () =>
                                  setState(() => _markdown = !_markdown),
                              icon: const Icon(Icons.text_format, size: 18))),
                    const Spacer(),
                    Text('Enter 发送 · Shift+Enter 换行',
                        style: TextStyle(color: p.muted, fontSize: 11)),
                    const SizedBox(width: 10),
                    ValueListenableBuilder<TextEditingValue>(
                        valueListenable: _text,
                        builder: (_, value, __) => SplitButton<_SendAction>(
                                key: const ValueKey('conversation-send'),
                                label: widget.sending ? '发送中…' : '发送',
                                menuTooltip: '发送选项',
                                variant: SplitButtonVariant.filled,
                                onPressed: !widget.sending &&
                                        value.text.trim().isNotEmpty &&
                                        value.composing.isCollapsed
                                    ? _send
                                    : null,
                                menuEnabled: !widget.sending,
                                onSelected: _selectSendAction,
                                actions: [
                                  ..._sendActions,
                                  if (widget.onImage != null) ...[
                                    const SplitButtonAction(
                                        value: _SendAction.screenshot,
                                        icon: Icons.screenshot_monitor,
                                        label: '截取本机屏幕…'),
                                    const SplitButtonAction(
                                        value: _SendAction.clipboard,
                                        icon: Icons.paste,
                                        label: '粘贴剪贴板图片…'),
                                  ]
                                ])),
                  ]),
                ])));
  }
}
