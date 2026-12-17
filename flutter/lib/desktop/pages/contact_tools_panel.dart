import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';
import '../../models/contact_model.dart';
import 'contact_devices.dart';
import 'workspace_data.dart';

class ContactHardwarePanel extends StatelessWidget {
  final WorkspaceHost host;
  final ValueChanged<WorkspaceAction> onOpen;
  const ContactHardwarePanel(
      {required this.host, required this.onOpen, super.key});

  @override
  Widget build(BuildContext context) => _ContactToolSection(
          icon: Icons.memory_outlined,
          title: '${host.name} 的硬件',
          description: '通过这台电脑操作外接设备、读取日志和运行调试工具。',
          children: [
            _ToolAction(
                title: '硬件终端',
                description: '在对方主机执行 USB / COM 枚举、串口读写、SSH 与烧录工具。',
                icon: Icons.terminal_rounded,
                onTap: () => onOpen(WorkspaceAction.terminal)),
            _ToolAction(
                title: '日志与固件文件',
                description: '浏览对方目录，取回日志，上传本机生成的固件。',
                icon: Icons.folder_open_outlined,
                onTap: () => onOpen(WorkspaceAction.files)),
            _ToolAction(title: '设备与日志', description: '查看对方提供的串口、USB 设备与任务日志。',
                icon: Icons.usb, onTap: () => showDialog<void>(context: context,
                    builder: (_) => ContactDevices(host: host))),
          ]);
}

class ContactConnectionPanel extends StatefulWidget {
  final WorkspaceHost host;
  final ValueChanged<ContactConnectionAction> onExtra;
  final Future<ContactConnectionPreferences> Function() load, forget;
  final Future<ContactConnectionPreferences> Function(bool) remember;
  const ContactConnectionPanel(
      {required this.host,
      required this.onExtra,
      required this.load,
      required this.remember,
      required this.forget,
      super.key});

  @override
  State<ContactConnectionPanel> createState() => _ContactConnectionPanelState();
}

class _ContactConnectionPanelState extends State<ContactConnectionPanel> {
  ContactConnectionPreferences? _preferences;
  bool _busy = true;
  String? _error;

  @override
  void initState() {
    super.initState();
    _change(widget.load);
  }

  Future<void> _change(
      Future<ContactConnectionPreferences> Function() action) async {
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final preferences = await action();
      if (mounted) setState(() => _preferences = preferences);
    } catch (error) {
      if (mounted) setState(() => _error = '连接设置未能更新：$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Widget _metaRow(BuildContext context, String label, String value,
      {bool emphasize = false}) {
    final p = DeskPalette.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 6),
      child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        SizedBox(
          width: 56,
          child: Text(label,
              style: TextStyle(
                  color: p.muted, fontSize: 12, fontWeight: FontWeight.w500)),
        ),
        const SizedBox(width: 10),
        Expanded(
          child: SelectableText(value,
              style: DeskTokens.mono.copyWith(
                  color: p.text,
                  fontSize: emphasize ? 13 : 12,
                  fontWeight: emphasize ? FontWeight.w600 : FontWeight.w400)),
        ),
      ]),
    );
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context), preferences = _preferences;
    final windows = widget.host.platform.toLowerCase() == 'windows';
    return _ContactToolSection(
        icon: Icons.lan_outlined,
        title: '连接 ${widget.host.name}',
        description: '所有连接都指向当前联系人。',
        children: [
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 6),
            decoration: BoxDecoration(
              color: p.surfaceAlt,
              borderRadius: BorderRadius.circular(11),
              border: Border.all(color: p.border),
            ),
            child: Column(children: [
              _metaRow(context, '连接码', widget.host.id, emphasize: true),
              Divider(height: 1, color: p.border.withOpacity(0.65)),
              _metaRow(
                  context,
                  'IP',
                  widget.host.addresses.isEmpty
                      ? '尚无记录'
                      : widget.host.addresses),
              Divider(height: 1, color: p.border.withOpacity(0.65)),
              _metaRow(context, '状态', widget.host.status),
            ]),
          ),
          const SizedBox(height: 14),
          Wrap(spacing: 8, runSpacing: 8, children: [
            for (final action in ContactConnectionAction.values)
              if (action != ContactConnectionAction.rdp ||
                  (windows && defaultTargetPlatform == TargetPlatform.windows))
                Tooltip(
                  message: contactConnectionLabel(action),
                  child: OutlinedButton.icon(
                      key: ValueKey('connect-${action.name}'),
                      style: OutlinedButton.styleFrom(
                        padding: const EdgeInsets.symmetric(
                            horizontal: 12, vertical: 8),
                        minimumSize: const Size(0, 34),
                      ),
                      onPressed: () => widget.onExtra(action),
                      icon: Icon(switch (action) {
                        ContactConnectionAction.tunnel => Icons.route_outlined,
                        ContactConnectionAction.rdp =>
                          Icons.connected_tv_outlined,
                        ContactConnectionAction.camera =>
                          Icons.videocam_outlined,
                      }, size: 16),
                      label: Text(contactConnectionLabel(action))),
                ),
          ]),
          const SizedBox(height: 18),
          Container(
            padding: const EdgeInsets.fromLTRB(14, 12, 14, 14),
            decoration: BoxDecoration(
              color: p.surfaceAlt,
              borderRadius: BorderRadius.circular(11),
              border: Border.all(color: p.border),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(children: [
                  Expanded(
                      child: Text('登录偏好',
                          style: TextStyle(
                              color: p.text,
                              fontSize: 14,
                              fontWeight: FontWeight.w600))),
                  IconButton(
                      tooltip: '刷新连接设置',
                      padding: EdgeInsets.zero,
                      constraints:
                          const BoxConstraints.tightFor(width: 30, height: 30),
                      splashRadius: 16,
                      onPressed: _busy ? null : () => _change(widget.load),
                      icon: const Icon(Icons.refresh_rounded, size: 17)),
                ]),
                if (_busy)
                  const Padding(
                    padding: EdgeInsets.only(top: 8),
                    child: LinearProgressIndicator(minHeight: 2),
                  ),
                if (_error != null)
                  Container(
                      margin: const EdgeInsets.only(top: 10),
                      padding: const EdgeInsets.symmetric(
                          horizontal: 10, vertical: 8),
                      decoration: BoxDecoration(
                        color: p.dangerSoft,
                        borderRadius: BorderRadius.circular(8),
                        border: Border.all(color: p.danger.withOpacity(0.3)),
                      ),
                      child: Text(_error!,
                          style: TextStyle(
                              color: Theme.of(context).colorScheme.error,
                              fontSize: 12))),
                if (preferences != null) ...[
                  const SizedBox(height: 6),
                  Divider(height: 1, color: p.border),
                  SwitchListTile.adaptive(
                      key: const ValueKey('remember-password'),
                      dense: true,
                      contentPadding: EdgeInsets.zero,
                      title: Text('记住密码',
                          style: TextStyle(
                              color: p.text,
                              fontSize: 13,
                              fontWeight: FontWeight.w600)),
                      subtitle: Text('成功连接后保存此联系人的密码；关闭会清除已保存的密码。',
                          style: TextStyle(color: p.muted, fontSize: 12)),
                      value: preferences.rememberPassword,
                      onChanged: _busy
                          ? null
                          : (value) => _change(() => widget.remember(value))),
                  const SizedBox(height: 6),
                  Wrap(
                    alignment: WrapAlignment.spaceBetween,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    spacing: 10,
                    runSpacing: 8,
                    children: [
                      DeskStatusBadge(
                        label: preferences.hasPassword
                            ? '已保存此联系人的密码'
                            : '尚未保存密码，下次连接时输入',
                        color: preferences.hasPassword ? p.success : p.muted,
                        backgroundColor:
                            preferences.hasPassword ? p.successSoft : p.surface,
                        showDot: preferences.hasPassword,
                      ),
                      OutlinedButton.icon(
                          key: const ValueKey('forget-password'),
                          style: OutlinedButton.styleFrom(
                            padding: const EdgeInsets.symmetric(
                                horizontal: 12, vertical: 7),
                            minimumSize: const Size(0, 32),
                          ),
                          onPressed: _busy || !preferences.hasPassword
                              ? null
                              : () => _change(widget.forget),
                          icon: const Icon(Icons.key_off_outlined, size: 15.5),
                          label: const Text('清除已保存的密码')),
                    ],
                  ),
                ],
              ],
            ),
          ),
        ]);
  }
}

class _ContactToolSection extends StatelessWidget {
  final IconData icon;
  final String title, description;
  final List<Widget> children;
  const _ContactToolSection(
      {required this.icon, required this.title, required this.description, required this.children});
  @override
  Widget build(BuildContext context) {
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      DeskSectionHeading(icon, title, subtitle: description),
      const SizedBox(height: 20),
      ...children,
    ]);
  }
}

class _ToolAction extends StatelessWidget {
  final String title, description;
  final IconData icon;
  final VoidCallback onTap;
  const _ToolAction(
      {required this.title,
      required this.description,
      required this.icon,
      required this.onTap});
  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Padding(
        padding: const EdgeInsets.only(bottom: 10),
        child: Container(
            decoration: BoxDecoration(
                color: p.surface,
                border: Border.all(color: p.border),
                borderRadius: BorderRadius.circular(12),
                boxShadow: p.subtleShadow),
            clipBehavior: Clip.antiAlias,
            child: Material(
                color: Colors.transparent,
                child: ListTile(
                    contentPadding:
                        const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
                    leading: DeskIconTile(icon),
                    title: Text(title,
                        style: TextStyle(
                            color: p.text,
                            fontSize: 14,
                            fontWeight: FontWeight.w600)),
                    subtitle: Padding(
                        padding: const EdgeInsets.only(top: 5),
                        child: Text(description,
                            style: TextStyle(
                                color: p.muted, fontSize: 12, height: 1.55))),
                    trailing:
                        Icon(Icons.chevron_right_rounded, color: p.muted, size: 19),
                    onTap: onTap))));
  }
}
