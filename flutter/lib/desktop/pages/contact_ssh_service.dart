import 'dart:async';
import 'dart:io';
import 'dart:convert';
import 'package:crypto/crypto.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../models/contact_ssh.dart';
import '../../models/contact_workspace_bridge.dart';
import '../../models/platform_model.dart';
import 'workspace_data.dart';

class ContactSshService extends StatefulWidget {
  final WorkspaceHost host;
  final bool enabled;
  final String Function(String, String) option;
  const ContactSshService(
      {required this.host,
      required this.enabled,
      required this.option,
      super.key});
  @override
  State<ContactSshService> createState() => _ContactSshServiceState();
}

class _ContactSshServiceState extends State<ContactSshService> {
  final _user = TextEditingController();
  final _ip = TextEditingController();
  final _port = TextEditingController();
  late String _target;
  String _route = 'auto';
  Map? _published;
  String? _message;
  bool _busy = false;
  bool get _windows =>
      widget.host.platform.isEmpty ||
      widget.host.platform.toLowerCase() == 'windows';
  String get _kind => _target == 'wsl-sshd' ? 'linux' : 'windows';
  String opt(String key) => widget.option(widget.host.id, key);

  @override
  void initState() {
    super.initState();
    _target =
        _windows && opt('ssh-wsl-service') != 'wsl-sshd' ? 'wsl' : 'wsl-sshd';
    final raw = opt('ssh-published-profiles');
    if (raw.isNotEmpty) {
      try { final value = jsonDecode(raw); _published = value is Map ? value : null; } on FormatException { _published = null; }
      if (_published != null) {
        _target = _published!['windows'] != null ? 'windows' :
            (_published!['wsl']?['mode'] == 'windows' ? 'wsl' : 'wsl-sshd');
      }
    }
    _load();
  }

  void _load() {
    final endpoint = _published?[_target == 'wsl-sshd' ? 'wsl' : 'windows'];
    _user.text = endpoint?['user'] ?? opt('ssh-$_kind-user');
    _ip.text = opt('ssh-$_kind-tail-ip');
    final port = opt('ssh-$_kind-port');
    _port.text = endpoint?['port']?.toString() ?? (port.isEmpty ? (_kind == 'linux' ? '2222' : '22') : port);
    _message = null;
  }

  Future<void> _confirmKey() async {
    final key = opt('ssh-advertised-host-key');
    String fingerprint(String line) =>
        'SHA256:${base64.encode(sha256.convert(base64.decode(line.split(' ')[1])).bytes).replaceAll('=', '')}';
    final accept = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
                title: const Text('核对对端的新 SSH 指纹'),
                content: SelectableText(
                    '请在对端确认新指纹，再允许下一次 SSH 登录。\n\n原指纹\n${fingerprint(opt('ssh-first-host-key'))}\n\n新指纹\n${fingerprint(key)}'),
                actions: [
                  TextButton(
                      onPressed: () => Navigator.pop(context, false),
                      child: const Text('取消')),
                  FilledButton(
                      onPressed: () => Navigator.pop(context, true),
                      child: const Text('已核对新指纹')),
                ]));
    if (mounted && accept == true && opt('ssh-advertised-host-key') == key) {
      bind.mainSetPeerOptionSync(
          id: widget.host.id, key: 'ssh-first-host-key', value: key);
      setState(() => _message = '已保存核对过的新指纹。');
    }
  }

  Future<void> _connect({bool copy = false}) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _message = null;
    });
    try {
      final peer = widget.host.id;
      await ContactWorkspaceBridge.request('ssh-authorize', peer);
      if (!mounted) return;
      final port = int.tryParse(_port.text.trim());
      if (port == null || port < 1 || port > 65535)
        throw const FormatException('请输入 1 至 65535 之间的端口。');
      final address = _ip.text.trim();
      if (address.isNotEmpty) {
        final bytes = InternetAddress.tryParse(address)?.rawAddress;
        final overlay = bytes != null &&
            (bytes.length == 4
                ? bytes[0] == 100 && bytes[1] >= 64 && bytes[1] < 128
                : bytes[0] == 0xfd &&
                    bytes[1] == 0x7a &&
                    bytes[2] == 0x11 &&
                    bytes[3] == 0x5c &&
                    bytes[4] == 0xa1 &&
                    bytes[5] == 0xe0);
        if (!overlay) throw const FormatException('请输入对方的 Tailscale IP。');
      }
      for (final entry in {
        if (_published == null) 'user': _user.text.trim(),
        'tail-ip': address,
        if (_published == null) 'port': '$port'
      }.entries) {
        bind.mainSetPeerOptionSync(
            id: peer, key: 'ssh-$_kind-${entry.key}', value: entry.value);
      }
      if (_published == null && _target != 'windows') {
        bind.mainSetPeerOptionSync(
            id: peer, key: 'ssh-wsl-service', value: _target);
      }
      final target = _published == null ? _target :
          (_target == 'windows' ? 'published-windows' : 'published-wsl');
      if (copy) {
        final command = await prepareContactSsh(peer, target, _route);
        await Clipboard.setData(ClipboardData(text: command.shellCommand));
        _message = Platform.isWindows ? '已复制，可粘贴到 PowerShell。' : '已复制，可粘贴到终端。';
      } else {
        _message = await launchContactSsh(peer, target, _route,
            stillOpen: () => mounted);
      }
    } catch (e) {
      _message = e.toString();
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  void dispose() {
    _user.dispose();
    _port.dispose();
    _ip.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final enabled = widget.enabled && !_busy;
    if (_published != null && _published!['wsl'] == null && _published!['windows'] == null) {
      return const Text('对方尚未提供 SSH 终端。可在对方的「设置 → 本机访问」配置。');
    }
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      DropdownButtonFormField<String>(
        value: _target,
        decoration: const InputDecoration(labelText: '登录环境'),
        items: [
          if (_windows && (_published == null || _published!['wsl']?['mode'] == 'windows'))
            const DropdownMenuItem(
                value: 'wsl', child: Text('WSL · 通过 Windows 登录')),
          if (_windows && (_published == null || _published!['windows'] != null))
            const DropdownMenuItem(value: 'windows', child: Text('Windows')),
          if (_published == null || _published!['wsl']?['mode'] == 'direct') const DropdownMenuItem(
              value: 'wsl-sshd', child: Text('WSL · 登录 Linux SSH 服务')),
        ],
        onChanged: enabled
            ? (v) => setState(() {
                  _target = v!;
                  _load();
                })
            : null,
      ),
      Text(_kind == 'linux'
          ? '使用目标发行版的 Linux 用户名和 SSH 端口。'
          : '使用对端的 Windows 账号。首次登录时，SSH 可能要求输入该账号的密码。'),
      ExpansionTile(title: const Text('SSH 路径与账号'), children: [
        DropdownButtonFormField<String>(
            value: _route,
            decoration: const InputDecoration(labelText: '连接路径'),
            items: const [
              DropdownMenuItem(value: 'auto', child: Text('自动 · NearDesk 优先')),
              DropdownMenuItem(value: 'neardesk', child: Text('NearDesk')),
              DropdownMenuItem(value: 'tailscale', child: Text('Tailscale')),
            ],
            onChanged: enabled ? (v) => setState(() => _route = v!) : null),
        TextField(
            controller: _user,
            readOnly: _published != null,
            enabled: enabled,
            decoration: InputDecoration(
                labelText: '登录用户名',
                hintText:
                    _kind == 'linux' ? '目标发行版的用户名' : '默认使用配对时识别的 Windows 用户')),
        TextField(
            controller: _port,
            readOnly: _published != null,
            enabled: enabled,
            keyboardType: TextInputType.number,
            decoration: const InputDecoration(labelText: 'SSH 端口')),
        TextField(
            controller: _ip,
            enabled: enabled,
            decoration: InputDecoration(
                labelText: '对端 Tailscale IP',
                hintText: opt('ssh-advertised-tail-ip').isEmpty
                    ? '配对后自动识别，也可手动填写'
                    : opt('ssh-advertised-tail-ip'))),
      ]),
      if (_kind == 'windows' &&
          opt('ssh-first-host-key').isNotEmpty &&
          opt('ssh-advertised-host-key').isNotEmpty &&
          opt('ssh-first-host-key') != opt('ssh-advertised-host-key'))
        TextButton(
            onPressed: enabled ? _confirmKey : null,
            child: const Text('核对变更的 SSH 主机指纹')),
      Align(
          alignment: Alignment.centerLeft,
          child: FilledButton.icon(
              icon: const Icon(Icons.open_in_new),
              onPressed: enabled ? () => unawaited(_connect()) : null,
              label: const Text('打开 WezTerm'))),
      TextButton(
          onPressed: enabled ? () => unawaited(_connect(copy: true)) : null,
          child: const Text('复制终端命令')),
      if (_busy) const LinearProgressIndicator(),
      if (_message != null) SelectableText(_message!),
      const Padding(
          padding: EdgeInsets.symmetric(vertical: 8),
          child: Text(
              '本地 AI 可通过 NearDesk MCP 的 neardesk_ssh 获取同一联系人的 SSH 命令。自动登录使用本机 SSH 密钥。')),
    ]);
  }
}
