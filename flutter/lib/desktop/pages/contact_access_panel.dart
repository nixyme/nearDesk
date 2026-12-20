import 'dart:convert';
import 'package:flutter/material.dart';
import '../../models/platform_model.dart';
import '../../common/desk_tokens.dart';
import 'workspace_data.dart';
import 'workspace_preferences.dart';
import '../widgets/local_config_guard.dart';

class _AccessPermission {
  final String key, label;
  final String? description;
  const _AccessPermission(this.key, this.label, [this.description]);
}

class _AccessGroup {
  final String key, title, description;
  final IconData icon;
  final List<_AccessPermission> permissions;
  const _AccessGroup(
      this.key, this.title, this.description, this.icon, this.permissions);
}

const _groups = <_AccessGroup>[
  _AccessGroup(
      'desktop', '桌面操作', '查看画面、操作键鼠、录制会话', Icons.desktop_windows_outlined, [
    _AccessPermission('desktop', '查看桌面'),
    _AccessPermission('keyboard', '控制键盘与鼠标'),
    _AccessPermission('recording', '录制远程会话'),
  ]),
  _AccessGroup('files', '文件与共享', '传输、剪贴板、打印', Icons.folder_outlined, [
    _AccessPermission('file', '传输文件'),
    _AccessPermission('clipboard', '共享剪贴板'),
    _AccessPermission('printer', '远程打印'),
  ]),
  _AccessGroup('tools', '终端与外接设备', '命令、SSH、AI 工具、USB 与串口', Icons.usb_outlined, [
    _AccessPermission('terminal', '执行终端命令', '运行本机脚本和工具，包括串口调试与开发板工具。'),
    _AccessPermission(
        'tunnel', '使用网络与 AI 通道', '允许已验证的联系人查看本机系统信息、连接 SSH 和网络隧道。AI 工具沿用已授予的设备权限。'),
  ]),
  _AccessGroup('media', '声音与摄像头', '听取本机声音、查看摄像头', Icons.videocam_outlined, [
    _AccessPermission('audio', '听取本机声音'),
    _AccessPermission('camera', '查看本机摄像头'),
  ]),
  _AccessGroup('session', '会话管理', '重启电脑、暂停本机输入、隐私模式', Icons.tune_outlined, [
    _AccessPermission('restart', '重启本机'),
    _AccessPermission('block-input', '暂停本机键盘与鼠标', '远程操作期间，暂时阻止本机的键盘与鼠标输入。'),
    _AccessPermission('privacy-mode', '开启隐私模式', '远程操作期间，隐藏本机屏幕上的会话画面。'),
  ]),
];

Future<void> showContactAccessDialog(
        BuildContext context, WorkspaceHost host) =>
    showDialog<void>(
        context: context,
        builder: (context) => WorkspacePreferencesTheme(
            child: Builder(builder: (context) {
              final p = DeskPalette.of(context);
              return Dialog(
                  insetPadding: const EdgeInsets.all(24),
                  clipBehavior: Clip.antiAlias,
                  child: ConstrainedBox(
                      constraints:
                          const BoxConstraints(maxWidth: 640, maxHeight: 760),
                      child: Column(mainAxisSize: MainAxisSize.min, children: [
                        Container(
                          padding: const EdgeInsets.fromLTRB(22, 16, 12, 16),
                          decoration: BoxDecoration(
                              color: p.surface,
                              border:
                                  Border(bottom: BorderSide(color: p.border))),
                          child: Row(children: [
                            Expanded(
                                child: Text('对本机的访问权限',
                                    style: TextStyle(
                                        color: p.text,
                                        fontSize: 16.5,
                                        fontWeight: FontWeight.w600,
                                        letterSpacing: -.2))),
                            IconButton(
                                tooltip: '关闭',
                                style: IconButton.styleFrom(
                                  fixedSize: const Size(32, 32),
                                  shape: RoundedRectangleBorder(
                                      borderRadius: BorderRadius.circular(8)),
                                ),
                                onPressed: () => Navigator.pop(context),
                                icon: Icon(Icons.close,
                                    size: 18, color: p.muted))
                          ]),
                        ),
                        Flexible(
                            child: SingleChildScrollView(
                                padding: const EdgeInsets.all(24),
                                child: LocalConfigGuard(
                                    child: ContactAccessPanel(host: host)))),
                      ])));
            })));

class ContactAccessPanel extends StatefulWidget {
  final WorkspaceHost host;
  final Future<Map<String, dynamic>> Function(Map<String, dynamic>)? request;
  const ContactAccessPanel({required this.host, this.request, super.key});
  @override
  State<ContactAccessPanel> createState() => _ContactAccessPanelState();
}

class _ContactAccessPanelState extends State<ContactAccessPanel> {
  bool _loading = true, _busy = false, _allowed = true, _configured = false;
  bool _relaySupported = false, _relay = false;
  String _revision = '', _key = '';
  String? _error, _notice;
  Map<String, bool> _permissions = {
    for (final group in _groups)
      for (final item in group.permissions) item.key: true
  };
  Future<Map<String, dynamic>> _request(Map<String, dynamic> values) async {
    final request = {'peer': widget.host.id, ...values};
    final response = widget.request != null
        ? await widget.request!(request)
        : Map<String, dynamic>.from(jsonDecode(await bind.mainGetCommon(
            key: 'contact-access:${jsonEncode(request)}')));
    if (response['error'] != null) {
      throw StateError(response['error'].toString());
    }
    return response;
  }

  @override
  void initState() {
    super.initState();
    _load();
  }

  void _accept(Map<String, dynamic> value) {
    _revision = value['revision'] as String;
    _key = value['verified_key'] as String? ?? '';
    final rule = value['rule'] as Map?;
    _configured = rule != null;
    _allowed = rule?['allowed'] != false;
    _relaySupported = value['device_relay_supported'] == true;
    _relay = _relaySupported && rule?['device_relay'] == true;
    _permissions = {
      for (final group in _groups)
        for (final item in group.permissions)
          item.key:
              rule == null || (rule['permissions'] as Map)[item.key] == true
    };
  }

  Future<void> _load() async {
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final value = await _request({'op': 'load'});
      if (mounted) setState(() => _accept(value));
    } catch (e) {
      if (mounted) setState(() => _error = e.toString());
    } finally {
      if (mounted) setState(() => _loading = false);
    }
  }

  Future<void> _save({bool reset = false}) async {
    setState(() {
      _busy = true;
      _error = null;
      _notice = null;
    });
    try {
      final value = await _request({
        'op': reset ? 'reset' : 'save',
        'revision': _revision,
        'rule': {
          'key': _key,
          'allowed': _allowed,
          'permissions': _permissions,
          if (_relaySupported) 'device_relay': _relay,
        }
      });
      if (mounted) {
        setState(() {
          _accept(value);
          _notice = reset ? '已恢复本机默认权限' : '权限已保存，受影响的连接将重新验证';
        });
      }
    } catch (e) {
      if (mounted) setState(() => _error = e.toString());
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  bool get _editable => !_busy && _allowed && _key.isNotEmpty;

  void _select(Iterable<String> keys, bool value) {
    setState(() {
      for (final key in keys) {
        _permissions[key] = value;
      }
      _notice = null;
    });
  }

  Widget _group(BuildContext context, _AccessGroup group) {
    final p = DeskPalette.of(context);
    final selected = group.permissions
        .where((item) => _permissions[item.key] == true)
        .length;
    final total = group.permissions.length;
    return Container(
        margin: const EdgeInsets.only(bottom: 10),
        decoration: BoxDecoration(
            color: p.surface,
            border: Border.all(color: p.border),
            borderRadius: BorderRadius.circular(12),
            boxShadow: p.subtleShadow),
        clipBehavior: Clip.antiAlias,
        child: ExpansionTile(
            key: ValueKey('contact-access-group-${group.key}'),
            shape: const Border(),
            collapsedShape: const Border(),
            tilePadding: const EdgeInsets.fromLTRB(8, 4, 14, 4),
            childrenPadding: const EdgeInsets.fromLTRB(12, 0, 12, 10),
            leading: Semantics(
                label: '${group.title}整组权限',
                child: Checkbox(
                    key: ValueKey('contact-access-select-${group.key}'),
                    tristate: true,
                    value: selected == total
                        ? true
                        : selected == 0
                            ? false
                            : null,
                    onChanged: _editable
                        ? (_) => _select(group.permissions.map((p) => p.key),
                            selected != total)
                        : null)),
            title: Row(children: [
              Icon(group.icon, color: p.muted, size: 17.5),
              const SizedBox(width: 8),
              Expanded(
                  child: Text(group.title,
                      style: TextStyle(
                          color: p.text,
                          fontSize: 14,
                          fontWeight: FontWeight.w600))),
              const SizedBox(width: 8),
              Container(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                  decoration: BoxDecoration(
                      color: selected == total ? p.accentSoft : p.inset,
                      borderRadius: BorderRadius.circular(999)),
                  child: Text('$selected/$total',
                      style: DeskTokens.mono.copyWith(
                          color: selected == total ? p.accent : p.muted,
                          fontSize: 11.5,
                          fontWeight: FontWeight.w600))),
            ]),
            subtitle: Padding(
                padding: const EdgeInsets.only(top: 4),
                child: Text(group.description,
                    style:
                        TextStyle(color: p.muted, fontSize: 12, height: 1.5))),
            children: [
              Divider(height: 1, color: p.border),
              for (final item in group.permissions)
                CheckboxListTile(
                    key: ValueKey('contact-access-permission-${item.key}'),
                    dense: true,
                    controlAffinity: ListTileControlAffinity.leading,
                    contentPadding: const EdgeInsets.symmetric(horizontal: 4),
                    title: Text(item.label,
                        style: TextStyle(color: p.text, fontSize: 13)),
                    subtitle: item.description == null
                        ? null
                        : Text(item.description!,
                            style: TextStyle(
                                color: p.muted, fontSize: 12, height: 1.5)),
                    value: _permissions[item.key],
                    onChanged: _editable
                        ? (v) => _select([item.key], v == true)
                        : null),
            ]));
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    if (_loading) {
      return const Padding(
          padding: EdgeInsets.all(32),
          child: Center(child: CircularProgressIndicator()));
    }
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      DeskSectionHeading(Icons.admin_panel_settings_outlined, '允许 ${widget.host.name} 在本机做什么',
          subtitle: '按用途整组选取，需要时展开调整。保存后会记住本次设置。'),
      const SizedBox(height: 12),
      if (_key.isEmpty)
        Container(
            margin: const EdgeInsets.only(bottom: 12),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
            decoration: BoxDecoration(
                color: p.warningSurface,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: p.amber.withOpacity(.32))),
            child: Text('尚未验证此设备身份。请先连接一次，再点击重新加载权限。',
                style: TextStyle(color: p.amber, fontSize: 12.5, height: 1.55))),
      Container(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 4),
        decoration: BoxDecoration(
            color: p.surfaceAlt,
            borderRadius: BorderRadius.circular(12),
            border: Border.all(color: p.border)),
        child: SwitchListTile(
            key: const ValueKey('contact-access-allowed'),
            contentPadding: EdgeInsets.zero,
            title: Text('允许访问本机',
                style: TextStyle(
                    color: p.text, fontSize: 14, fontWeight: FontWeight.w600)),
            subtitle: Text(
                _allowed
                    ? '已选择 ${_permissions.values.where((v) => v).length}/${_permissions.length} 项权限'
                    : '已暂停访问，保留下面的权限选择',
                style: TextStyle(color: p.muted, fontSize: 12)),
            value: _allowed,
            onChanged: _busy || _key.isEmpty
                ? null
                : (v) => setState(() {
                      _allowed = v;
                      _notice = null;
                    })),
      ),
      Align(
          alignment: Alignment.centerRight,
          child: TextButton.icon(
              key: const ValueKey('contact-access-allow-all'),
              onPressed: _busy || _key.isEmpty
                  ? null
                  : () {
                      _allowed = true;
                      _select(_permissions.keys, true);
                    },
              icon: const Icon(Icons.done_all, size: 18),
              label: const Text('全部允许'))),
      for (final group in _groups) _group(context, group),
      if (_relaySupported)
        SwitchListTile(
          key: const ValueKey('contact-device-relay'),
          contentPadding: const EdgeInsets.symmetric(horizontal: 14),
          title: Text('允许这台设备借道本机',
              style: TextStyle(color: p.text, fontSize: 14, fontWeight: FontWeight.w600)),
          subtitle: Text(
              _permissions['tunnel'] == true
                  ? '仅为自己的设备开启。先从本机分别连接两台设备并记住密码。两台都获准后，本机会协助直连，必要时用本机带宽转发加密数据。'
                  : '已暂停借道。需先允许使用网络与 AI 通道。',
              style: TextStyle(color: p.muted, fontSize: 12, height: 1.5)),
          value: _relay,
          onChanged: _editable && (_relay || _permissions['tunnel'] == true)
              ? (v) => setState(() => _relay = v)
              : null,
        ),
      Text('连接方式沿用本机设置，AI 工具和外接设备沿用已有工具授权。',
          style: TextStyle(color: p.muted, fontSize: 12, height: 1.7)),
      if (_error != null)
        Padding(
            padding: const EdgeInsets.symmetric(vertical: 10),
            child: Text(_error!, style: TextStyle(color: p.amber))),
      if (_notice != null)
        Padding(
            padding: const EdgeInsets.symmetric(vertical: 10),
            child: Text(_notice!, style: TextStyle(color: p.accent))),
      const SizedBox(height: 14),
      Wrap(spacing: 10, runSpacing: 8, children: [
        FilledButton(
            key: const ValueKey('contact-access-save'),
            onPressed:
                _busy || _key.isEmpty || _revision.isEmpty ? null : _save,
            child: const Text('保存权限')),
        OutlinedButton(
            onPressed: _busy ? null : _load, child: const Text('重新加载')),
        if (_configured)
          TextButton(
              onPressed: _busy ? null : () => _save(reset: true),
              child: const Text('恢复默认权限')),
      ]),
    ]);
  }
}
