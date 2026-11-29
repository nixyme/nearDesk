import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';
import '../../models/contact_model.dart';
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
            Padding(
                padding: const EdgeInsets.only(top: 16),
                child: Text('设备列表尚未接入此界面；可在硬件终端查看实际连接的设备。',
                    style: TextStyle(
                        color: DeskPalette.of(context).muted,
                        fontSize: 12,
                        height: 1.7))),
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

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context), preferences = _preferences;
    final windows = widget.host.platform.toLowerCase() == 'windows';
    return _ContactToolSection(
        icon: Icons.lan_outlined,
        title: '连接 ${widget.host.name}',
        description: '所有连接都指向当前联系人。',
        children: [
          SelectableText(
              '连接码  ${widget.host.id}\nIP  ${widget.host.addresses.isEmpty ? "尚无记录" : widget.host.addresses}\n状态  ${widget.host.status}',
              style: DeskTokens.mono.copyWith(color: p.muted, height: 1.9)),
          const SizedBox(height: 18),
          Wrap(spacing: 10, runSpacing: 10, children: [
            for (final action in ContactConnectionAction.values)
              if (action != ContactConnectionAction.rdp ||
                  (windows && defaultTargetPlatform == TargetPlatform.windows))
                IconButton.outlined(
                    key: ValueKey('connect-${action.name}'),
                    tooltip: contactConnectionLabel(action),
                    onPressed: () => widget.onExtra(action),
                    icon: Icon(switch (action) {
                      ContactConnectionAction.tunnel => Icons.route_outlined,
                      ContactConnectionAction.rdp => Icons.connected_tv_outlined,
                      ContactConnectionAction.camera => Icons.videocam_outlined,
                    }, size: 18)),
          ]),
          const SizedBox(height: 24),
          Divider(color: p.border),
          const SizedBox(height: 12),
          Row(children: [
            Expanded(
                child: Text('登录偏好',
                    style: TextStyle(
                        color: p.text,
                        fontSize: 15,
                        fontWeight: FontWeight.w600))),
            IconButton(
                tooltip: '刷新连接设置',
                onPressed: _busy ? null : () => _change(widget.load),
                icon: const Icon(Icons.refresh, size: 19)),
          ]),
          if (_busy) const LinearProgressIndicator(minHeight: 2),
          if (_error != null)
            Padding(
                padding: const EdgeInsets.symmetric(vertical: 12),
                child: Text(_error!,
                    style: TextStyle(
                        color: Theme.of(context).colorScheme.error,
                        fontSize: 12))),
          if (preferences != null) ...[
            SwitchListTile.adaptive(
                key: const ValueKey('remember-password'),
                contentPadding: EdgeInsets.zero,
                title: const Text('记住密码', style: TextStyle(fontSize: 13)),
                subtitle: const Text('成功连接后保存此联系人的密码；关闭会清除已保存的密码。',
                    style: TextStyle(fontSize: 12)),
                value: preferences.rememberPassword,
                onChanged: _busy
                    ? null
                    : (value) => _change(() => widget.remember(value))),
            Text(preferences.hasPassword ? '已保存此联系人的密码' : '尚未保存密码，下次连接时输入',
                style: TextStyle(color: p.muted, fontSize: 12)),
            const SizedBox(height: 12),
            Align(
                alignment: Alignment.centerLeft,
                child: OutlinedButton.icon(
                    key: const ValueKey('forget-password'),
                    onPressed: _busy || !preferences.hasPassword
                        ? null
                        : () => _change(widget.forget),
                    icon: const Icon(Icons.key_off_outlined, size: 17),
                    label: const Text('清除已保存的密码'))),
          ],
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
        padding: const EdgeInsets.only(bottom: 12),
        child: Material(
            color: p.surface,
            shape: RoundedRectangleBorder(
                side: BorderSide(color: p.border),
                borderRadius: BorderRadius.circular(12)),
            clipBehavior: Clip.antiAlias,
            child: ListTile(
                contentPadding:
                    const EdgeInsets.symmetric(horizontal: 18, vertical: 10),
                leading: DeskIconTile(icon),
                title:
                    Text(title, style: TextStyle(color: p.text, fontSize: 14)),
                subtitle: Padding(
                    padding: const EdgeInsets.only(top: 7),
                    child: Text(description,
                        style: TextStyle(
                            color: p.muted, fontSize: 12, height: 1.6))),
                trailing: Icon(Icons.chevron_right, color: p.muted, size: 19),
                onTap: onTap)));
  }
}
