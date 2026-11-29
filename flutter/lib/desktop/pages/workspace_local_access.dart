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
                          padding: const EdgeInsets.fromLTRB(24, 20, 14, 20),
                          decoration: BoxDecoration(
                              color: p.surface,
                              border:
                                  Border(bottom: BorderSide(color: p.border))),
                          child: Row(children: [
                            Container(
                                width: 44,
                                height: 44,
                                decoration: BoxDecoration(
                                    color: p.accentSoft,
                                    borderRadius: BorderRadius.circular(12)),
                                child: Icon(Icons.laptop_outlined,
                                    color: p.accent, size: 24)),
                            const SizedBox(width: 14),
                            Expanded(
                                child: Column(
                                    crossAxisAlignment:
                                        CrossAxisAlignment.start,
                                    children: [
                                  Text('本机连接与访问',
                                      style: TextStyle(
                                          color: p.text,
                                          fontSize: 20,
                                          fontWeight: FontWeight.w600)),
                                  const SizedBox(height: 5),
                                  Text('让其他电脑连接到这里',
                                      style: TextStyle(
                                          color: p.muted, fontSize: 12)),
                                ])),
                            IconButton(
                                key: const ValueKey('local-access-close'),
                                tooltip: '关闭',
                                onPressed: () => Navigator.of(context).pop(),
                                icon: const Icon(Icons.close, size: 20)),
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
  final bool acceptsConnections, oneTimePassword;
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
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      if (widget.acceptsConnections) ...[
        _credential(context, '本机连接码', widget.id, false),
        const SizedBox(height: 14),
        if (widget.oneTimePassword)
          _credential(context, '连接密码', widget.password, true)
        else
          _surface(
              context,
              Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Row(children: [
                  Icon(Icons.verified_user_outlined, color: p.accent, size: 20),
                  const SizedBox(width: 10),
                  Text('访问验证',
                      style: TextStyle(
                          color: p.text,
                          fontSize: 14,
                          fontWeight: FontWeight.w600))
                ]),
                const SizedBox(height: 10),
                Text('当前使用确认连接或固定密码验证，不提供连接密码。',
                    style:
                        TextStyle(color: p.muted, fontSize: 12, height: 1.7)),
              ])),
        const SizedBox(height: 14),
        Text('将连接码提供给对方，即可从联系人会话连接本机。访问方式与权限可在安全设置中调整。',
            style: TextStyle(color: p.muted, fontSize: 12, height: 1.7)),
      ] else
        Text('此客户端仅用于连接其他电脑，不接受远程访问。',
            style: TextStyle(color: p.muted, fontSize: 13, height: 1.7)),
      if (_message != null)
        Padding(
            padding: const EdgeInsets.only(top: 12),
            child: Text(_message!,
                style: TextStyle(color: p.accent, fontSize: 12))),
      const SizedBox(height: 20),
      Wrap(spacing: 10, runSpacing: 10, children: [
        if (widget.onSecurity != null)
          FilledButton.icon(
              key: const ValueKey('local-access-security'),
              onPressed: widget.onSecurity,
              icon: const Icon(Icons.shield_outlined, size: 17),
              label: const Text('密码与访问权限')),
        if (widget.onTerminals != null)
          OutlinedButton.icon(onPressed: widget.onTerminals,
              icon: const Icon(Icons.terminal, size: 17), label: const Text('远程终端设置')),
        if (widget.onNetwork != null)
          OutlinedButton.icon(
              key: const ValueKey('local-access-network'),
              onPressed: widget.onNetwork,
              icon: const Icon(Icons.settings_ethernet, size: 17),
              label: const Text('连接设置')),
      ]),
      widget.notices,
      const SizedBox(height: 22),
      Divider(color: p.border),
      const SizedBox(height: 8),
      widget.status,
    ]);
  }

  Widget _surface(BuildContext context, Widget child) {
    final p = DeskPalette.of(context);
    return Container(
        padding: const EdgeInsets.all(18),
        decoration: BoxDecoration(
            color: p.surface,
            border: Border.all(color: p.border),
            borderRadius: BorderRadius.circular(12)),
        child: child);
  }

  Widget _credential(BuildContext context, String label,
      TextEditingController controller, bool password) {
    final p = DeskPalette.of(context);
    return ValueListenableBuilder<TextEditingValue>(
        valueListenable: controller,
        builder: (context, value, _) {
          final available = value.text.trim().isNotEmpty && value.text != '-';
          return _surface(
              context,
              Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Row(children: [
                  Expanded(
                      child: Text(label,
                          style: TextStyle(color: p.muted, fontSize: 12))),
                  if (password) ...[
                    IconButton(
                        key: const ValueKey('local-password-visibility'),
                        tooltip: _reveal ? '隐藏密码' : '显示密码',
                        onPressed: () => setState(() => _reveal = !_reveal),
                        icon: Icon(
                            _reveal
                                ? Icons.visibility_off_outlined
                                : Icons.visibility_outlined,
                            size: 18)),
                    IconButton(
                        key: const ValueKey('local-password-refresh'),
                        tooltip: '更新密码',
                        onPressed: _refreshing ? null : _refresh,
                        icon: Icon(Icons.refresh, size: 19, color: p.accent)),
                  ],
                  IconButton(
                      key: ValueKey(
                          password ? 'local-copy-password' : 'local-copy-id'),
                      tooltip: '复制$label',
                      onPressed:
                          available ? () => _copy(value.text, label) : null,
                      icon: Icon(Icons.copy_outlined,
                          size: 17, color: available ? p.accent : p.muted)),
                ]),
                TextField(
                    key: ValueKey(
                        password ? 'local-access-password' : 'local-access-id'),
                    controller: controller,
                    readOnly: true,
                    obscureText: password && !_reveal,
                    enableSuggestions: false,
                    autocorrect: false,
                    style: DeskTokens.mono.copyWith(
                        color: p.text,
                        fontSize: password ? 23 : 28,
                        letterSpacing: 2),
                    decoration: const InputDecoration(
                        isDense: true,
                        filled: false,
                        contentPadding: EdgeInsets.symmetric(vertical: 4),
                        border: InputBorder.none,
                        enabledBorder: InputBorder.none,
                        focusedBorder: InputBorder.none)),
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
