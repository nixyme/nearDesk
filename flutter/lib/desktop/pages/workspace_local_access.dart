import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import '../../common/desk_tokens.dart';
import 'workspace_preferences.dart';

class WorkspaceLocalAccessDialog extends StatelessWidget {
  final WidgetBuilder contentBuilder;
  const WorkspaceLocalAccessDialog({required this.contentBuilder, super.key});

  @override
  Widget build(BuildContext context) =>
      WorkspacePreferencesTheme(child: Builder(builder: (context) {
        final p = DeskPalette.of(context);
        return Dialog(
            insetPadding: const EdgeInsets.all(24),
            clipBehavior: Clip.antiAlias,
            child: ConstrainedBox(
                constraints:
                    const BoxConstraints(maxWidth: 620, maxHeight: 760),
                child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Container(
                          padding: const EdgeInsets.fromLTRB(22, 16, 12, 16),
                          decoration: BoxDecoration(
                              color: p.surface,
                              border:
                                  Border(bottom: BorderSide(color: p.border))),
                          child: Row(children: [
                            Expanded(
                                child: Column(
                                    crossAxisAlignment:
                                        CrossAxisAlignment.start,
                                    children: [
                                  Text('本机连接与访问',
                                      style: TextStyle(
                                          color: p.text,
                                          fontSize: 16.5,
                                          fontWeight: FontWeight.w600,
                                          letterSpacing: -.2)),
                                  const SizedBox(height: 2),
                                  Text('让其他电脑连接到这里',
                                      style: TextStyle(
                                          color: p.muted, fontSize: 12)),
                                ])),
                            IconButton(
                                key: const ValueKey('local-access-close'),
                                tooltip: '关闭',
                                style: IconButton.styleFrom(
                                  fixedSize: const Size(32, 32),
                                  shape: RoundedRectangleBorder(
                                      borderRadius: BorderRadius.circular(8)),
                                ),
                                onPressed: () => Navigator.of(context).pop(),
                                icon: Icon(Icons.close,
                                    size: 18, color: p.muted)),
                          ])),
                      Flexible(
                          child: SingleChildScrollView(
                              child: Container(
                                  color: p.background,
                                  padding: const EdgeInsets.all(24),
                                  child: contentBuilder(context)))),
                    ])));
      }));
}

class WorkspaceLocalAccessView extends StatefulWidget {
  final TextEditingController id, password;
  final bool acceptsConnections, oneTimePassword, embedded;
  final Future<void> Function() refreshPassword;
  final VoidCallback? onSecurity, onNetwork, onTerminals;
  final Widget notices, status;
  const WorkspaceLocalAccessView(
      {required this.id,
      required this.password,
      required this.acceptsConnections,
      required this.oneTimePassword,
      required this.refreshPassword,
      required this.notices,
      required this.status,
      this.embedded = false,
      this.onSecurity,
      this.onNetwork,
      this.onTerminals,
      super.key});
  @override
  State<WorkspaceLocalAccessView> createState() =>
      _WorkspaceLocalAccessViewState();
}

class _WorkspaceLocalAccessViewState extends State<WorkspaceLocalAccessView> {
  bool _reveal = false, _refreshing = false;
  String? _message;
  Future<void> _copy(String text, String label) async {
    try {
      await Clipboard.setData(ClipboardData(text: text));
      if (mounted) setState(() => _message = '$label已复制');
    } catch (_) {
      if (mounted) setState(() => _message = '复制失败，请重试');
    }
  }

  Future<void> _refresh() async {
    setState(() {
      _refreshing = true;
      _message = null;
    });
    try {
      await widget.refreshPassword();
    } catch (_) {
      if (mounted) setState(() => _message = '密码刷新失败，请重试');
    } finally {
      if (mounted) setState(() => _refreshing = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final embedded = widget.embedded;
    final securityAction = widget.onSecurity == null
        ? null
        : embedded
            ? OutlinedButton.icon(
                key: const ValueKey('local-access-security'),
                style: OutlinedButton.styleFrom(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 13, vertical: 8),
                  minimumSize: const Size(0, 34),
                ),
                onPressed: widget.onSecurity,
                icon: const Icon(Icons.shield_outlined, size: 15.5),
                label: const Text('密码与访问权限'))
            : FilledButton.icon(
                key: const ValueKey('local-access-security'),
                onPressed: widget.onSecurity,
                icon: const Icon(Icons.shield_outlined, size: 17),
                label: const Text('密码与访问权限'));
    final actions = <Widget>[
      if (securityAction != null) securityAction,
      if (widget.onTerminals != null)
        OutlinedButton.icon(
            onPressed: widget.onTerminals,
            icon: const Icon(Icons.terminal, size: 17),
            label: const Text('远程终端设置')),
      if (widget.onNetwork != null)
        OutlinedButton.icon(
            key: const ValueKey('local-access-network'),
            onPressed: widget.onNetwork,
            icon: const Icon(Icons.settings_ethernet, size: 17),
            label: const Text('连接设置')),
    ];
    Widget credentialsBlock() {
      final second = widget.oneTimePassword
          ? _credential(context, '连接密码', widget.password, true, embedded)
          : _verificationHint(context, embedded);
      if (!embedded) {
        return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          _credential(context, '本机连接码', widget.id, false, false),
          const SizedBox(height: 14),
          second,
        ]);
      }
      return LayoutBuilder(builder: (context, constraints) {
        final first = _credential(context, '本机连接码', widget.id, false, true);
        if (constraints.maxWidth < 540) {
          return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [first, const SizedBox(height: 10), second]);
        }
        return IntrinsicHeight(
          child: Row(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
            Expanded(child: first),
            const SizedBox(width: 12),
            Expanded(child: second),
          ]),
        );
      });
    }

    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      if (widget.acceptsConnections) ...[
        credentialsBlock(),
        SizedBox(height: embedded ? 12 : 14),
        if (embedded)
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 12,
            runSpacing: 10,
            children: [
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 520),
                child: Text(
                    '将连接码提供给对方，即可从联系人会话连接本机。访问方式与权限可在安全设置中调整。',
                    style:
                        TextStyle(color: p.muted, fontSize: 12, height: 1.55)),
              ),
              if (actions.isNotEmpty)
                Wrap(spacing: 8, runSpacing: 8, children: actions),
            ],
          )
        else
          Text('将连接码提供给对方，即可从联系人会话连接本机。访问方式与权限可在安全设置中调整。',
              style: TextStyle(color: p.muted, fontSize: 12, height: 1.7)),
      ] else
        Text('此客户端仅用于连接其他电脑，不接受远程访问。',
            style: TextStyle(color: p.muted, fontSize: 13, height: 1.7)),
      if (_message != null)
        Container(
            margin: const EdgeInsets.only(top: 10),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
                color: p.accentSoft,
                borderRadius: BorderRadius.circular(9),
                border: Border.all(color: p.accentBorder)),
            child: Text(_message!,
                style: TextStyle(
                    color: p.accent,
                    fontSize: 12.5,
                    fontWeight: FontWeight.w500))),
      if (!embedded && actions.isNotEmpty) ...[
        const SizedBox(height: 18),
        Wrap(spacing: 10, runSpacing: 10, children: actions),
      ],
      widget.notices,
      if (!embedded) ...[
        const SizedBox(height: 20),
        Divider(color: p.border),
        const SizedBox(height: 10),
        widget.status,
      ],
    ]);
  }

  Widget _verificationHint(BuildContext context, bool embedded) {
    final p = DeskPalette.of(context);
    final child = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        Row(children: [
          Icon(Icons.verified_user_outlined, color: p.muted, size: 16),
          const SizedBox(width: 7),
          Text('访问验证',
              style: TextStyle(
                  color: p.text, fontSize: 12.5, fontWeight: FontWeight.w600))
        ]),
        const SizedBox(height: 6),
        Text('当前使用确认连接或固定密码验证，不提供连接密码。',
            style: TextStyle(color: p.muted, fontSize: 12, height: 1.55)),
      ],
    );
    return embedded
        ? Container(
            padding: const EdgeInsets.fromLTRB(14, 12, 14, 12),
            decoration: BoxDecoration(
              color: p.surfaceAlt,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.border),
            ),
            child: child,
          )
        : _surface(context, child);
  }

  Widget _surface(BuildContext context, Widget child) {
    final p = DeskPalette.of(context);
    return Container(
        padding: const EdgeInsets.fromLTRB(16, 12, 12, 14),
        decoration: BoxDecoration(
            color: p.surface,
            border: Border.all(color: p.border),
            borderRadius: BorderRadius.circular(12),
            boxShadow: p.cardShadow),
        child: child);
  }

  Widget _credential(BuildContext context, String label,
      TextEditingController controller, bool password, bool embedded) {
    final p = DeskPalette.of(context);
    return ValueListenableBuilder<TextEditingValue>(
        valueListenable: controller,
        builder: (context, value, _) {
          final available = value.text.trim().isNotEmpty && value.text != '-';
          final actionButtons = <Widget>[
            if (password) ...[
              IconButton(
                  key: const ValueKey('local-password-visibility'),
                  tooltip: _reveal ? '隐藏密码' : '显示密码',
                  padding: EdgeInsets.zero,
                  constraints:
                      const BoxConstraints.tightFor(width: 28, height: 28),
                  splashRadius: 16,
                  style: IconButton.styleFrom(
                    fixedSize: const Size(28, 28),
                    minimumSize: const Size(28, 28),
                    padding: EdgeInsets.zero,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    shape: RoundedRectangleBorder(
                        borderRadius: BorderRadius.circular(7)),
                  ),
                  onPressed: () => setState(() => _reveal = !_reveal),
                  icon: Icon(
                      _reveal
                          ? Icons.visibility_off_outlined
                          : Icons.visibility_outlined,
                      size: 16.5)),
              IconButton(
                  key: const ValueKey('local-password-refresh'),
                  tooltip: '更新密码',
                  padding: EdgeInsets.zero,
                  constraints:
                      const BoxConstraints.tightFor(width: 28, height: 28),
                  splashRadius: 16,
                  style: IconButton.styleFrom(
                    fixedSize: const Size(28, 28),
                    minimumSize: const Size(28, 28),
                    padding: EdgeInsets.zero,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    shape: RoundedRectangleBorder(
                        borderRadius: BorderRadius.circular(7)),
                  ),
                  onPressed: _refreshing ? null : _refresh,
                  icon:
                      Icon(Icons.refresh_rounded, size: 16.5, color: p.muted)),
            ],
            IconButton(
                key: ValueKey(
                    password ? 'local-copy-password' : 'local-copy-id'),
                tooltip: '复制$label',
                padding: EdgeInsets.zero,
                constraints:
                    const BoxConstraints.tightFor(width: 28, height: 28),
                splashRadius: 16,
                style: IconButton.styleFrom(
                  fixedSize: const Size(28, 28),
                  minimumSize: const Size(28, 28),
                  padding: EdgeInsets.zero,
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                  shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(7)),
                ),
                onPressed: available ? () => _copy(value.text, label) : null,
                icon: Icon(Icons.copy_outlined,
                    size: 15.5,
                    color: available ? p.text : p.muted.withOpacity(.5))),
          ];
          final field = TextField(
              key: ValueKey(
                  password ? 'local-access-password' : 'local-access-id'),
              controller: controller,
              readOnly: true,
              obscureText: password && !_reveal,
              enableSuggestions: false,
              autocorrect: false,
              style: DeskTokens.mono.copyWith(
                  color: p.text,
                  fontSize: embedded
                      ? (password ? 18 : 20)
                      : (password ? 19 : 24),
                  fontWeight: FontWeight.w600,
                  letterSpacing: embedded ? 1.4 : 1.8),
              decoration: const InputDecoration(
                  isDense: true,
                  filled: false,
                  contentPadding: EdgeInsets.symmetric(vertical: 4),
                  border: InputBorder.none,
                  enabledBorder: InputBorder.none,
                  focusedBorder: InputBorder.none));
          if (embedded) {
            return Container(
              padding: const EdgeInsets.fromLTRB(14, 10, 10, 10),
              decoration: BoxDecoration(
                color: p.surfaceAlt,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: p.border),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisAlignment: MainAxisAlignment.spaceBetween,
                children: [
                  Row(children: [
                    Expanded(
                        child: Text(label,
                            style: TextStyle(
                                color: p.muted,
                                fontSize: 12,
                                fontWeight: FontWeight.w600))),
                    ...actionButtons,
                  ]),
                  const SizedBox(height: 6),
                  field,
                ],
              ),
            );
          }
          return _surface(
              context,
              Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Row(children: [
                  Expanded(
                      child: Text(label,
                          style: TextStyle(
                              color: p.muted,
                              fontSize: 12,
                              fontWeight: FontWeight.w600))),
                  ...actionButtons,
                ]),
                const SizedBox(height: 6),
                Container(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
                  decoration: BoxDecoration(
                    color: p.surfaceAlt,
                    borderRadius: BorderRadius.circular(9),
                    border: Border.all(color: p.border),
                  ),
                  child: field,
                ),
              ]));
        });
  }
}

class WorkspaceAccessNotice extends StatelessWidget {
  final String title, content, actionLabel;
  final String? helpLabel;
  final VoidCallback onAction;
  final VoidCallback? onClose, onHelp;
  const WorkspaceAccessNotice(
      {required this.title,
      required this.content,
      required this.actionLabel,
      required this.onAction,
      this.helpLabel,
      this.onClose,
      this.onHelp,
      super.key});
  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Container(
        margin: const EdgeInsets.only(top: 18),
        padding: const EdgeInsets.all(16),
        decoration: BoxDecoration(
            color: p.surface,
            borderRadius: BorderRadius.circular(12),
            border: Border.all(color: p.amber.withOpacity(.4))),
        child:
            Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Row(children: [
            Icon(Icons.info_outline, size: 18, color: p.amber),
            const SizedBox(width: 9),
            Expanded(
                child: Text(title.isEmpty ? '连接提示' : title,
                    style: TextStyle(
                        color: p.text,
                        fontSize: 13,
                        fontWeight: FontWeight.w600))),
            if (onClose != null)
              IconButton(
                  tooltip: '关闭提示',
                  onPressed: onClose,
                  icon: const Icon(Icons.close, size: 17)),
          ]),
          if (content.isNotEmpty)
            Padding(
                padding: const EdgeInsets.only(top: 10),
                child: Text(content,
                    style:
                        TextStyle(color: p.muted, fontSize: 12, height: 1.7))),
          if (actionLabel.isNotEmpty || onHelp != null)
            Padding(
                padding: const EdgeInsets.only(top: 12),
                child: Wrap(spacing: 10, runSpacing: 8, children: [
                  if (actionLabel.isNotEmpty)
                    OutlinedButton(
                        onPressed: onAction, child: Text(actionLabel)),
                  if (onHelp != null)
                    TextButton(
                        onPressed: onHelp, child: Text(helpLabel ?? '帮助')),
                ])),
        ]));
  }
}
