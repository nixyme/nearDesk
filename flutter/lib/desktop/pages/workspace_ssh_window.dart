import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:window_manager/window_manager.dart';

import '../../common/desk_tokens.dart';
import '../../main.dart' show kWindowId;
import '../../models/contact_model.dart';
import '../../models/contact_workspace_bridge.dart';
import '../../models/model.dart';
import '../../models/platform_model.dart';
import '../../models/workspace_connections.dart';
import 'workspace_data.dart';
import 'contact_ssh_service.dart';

class WorkspaceSshWindow extends StatefulWidget {
  final String Function(String, String) readPeerOption;
  const WorkspaceSshWindow({this.readPeerOption = _readPeerOption, super.key});
  static String _readPeerOption(String id, String key) =>
      bind.mainGetPeerOptionSync(id: id, key: key);
  @override
  State<WorkspaceSshWindow> createState() => _SshWindowState();
}

class _SshWindowState extends State<WorkspaceSshWindow>
    with WindowListener, MultiWindowListener {
  final _port = TextEditingController(text: '22');
  final _user = TextEditingController();
  List<WorkspaceHost> _hosts = [];
  String? _peer, _message;
  WorkspaceHost? _nextHost;
  FFI? _tunnel;
  int? _localPort;
  Future<void>? _stopping;
  bool _busy = false, _closing = false;
  WorkspaceHost? get _host => _hosts.where((h) => h.id == _peer).firstOrNull;

  @override
  void initState() {
    super.initState();
    if (kWindowId != null) {
      DesktopMultiWindow.addListener(this);
      windowManager.addListener(this);
      DesktopMultiWindow.setMethodHandler((call, from) async {
        if (from == 0 && call.method == sessionAction) {
          if (_tunnel == null || call.arguments['id'] != _tunnel!.sessionId.toString()) return false;
          if (call.arguments['close'] == true) {
            await _stop();
            if (mounted) setState(() => _message = '已断开 SSH 隧道');
          } else {
            await windowManager.show();
            await windowManager.focus();
          }
          return true;
        }
        if (from == 0 && call.method == 'stop-ssh') {
          _closing = true;
          try {
            await _stop();
            return true;
          } catch (_) {
            _closing = false;
            rethrow;
          }
        }
        return null;
      });
    }
    _run(_load);
  }

  Future<void> _load() async {
    final result = await ContactWorkspaceBridge.request('ssh-hosts', '');
    if (!mounted || _closing) return;
    final hosts = [
      for (final item in result['hosts'] as List)
        contactHostFromJson(Map<String, dynamic>.from(item))
    ];
    final requested = hosts.where((h) => h.id == result['selected']).firstOrNull;
    if (_tunnel != null) {
      if (requested != null) _nextHost = requested.id == _peer ? null : requested;
      return;
    }
    _hosts = hosts;
    if (requested != null) {
      if (_peer != requested.id) _select(requested.id);
    } else if (_host == null) {
      _select(_hosts.length == 1 ? _hosts.single.id : null);
    }
  }

  void _select(String? id) {
    _peer = id;
    _message = null;
    String option(String key) =>
        id == null ? '' : widget.readPeerOption(id, key);
    _user.text = option('ssh-login-user');
    final saved = option('ssh-service-port');
    _port.text = saved.isEmpty ? '22' : saved;
  }

  Future<void> _run(Future<void> Function() action) async {
    if (_busy || _closing) return;
    setState(() {
      _busy = true;
      _message = null;
    });
    try {
      await action();
    } catch (e) {
      if (mounted) _message = e.toString();
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _stop() => _stopping ??= Future.microtask(() async {
        try {
          final tunnel = _tunnel;
          if (tunnel != null) {
            tunnel.dialogManager.dismissAll();
            await tunnel.close();
            _tunnel = null;
          }
          _localPort = null;
          final next = _nextHost;
          _nextHost = null;
          if (next != null && mounted && !_closing) {
            if (!_hosts.any((h) => h.id == next.id)) _hosts.add(next);
            _select(next.id);
          }
        } finally {
          _stopping = null;
        }
      });

  @override
  void onWindowFocus() {
    if (mounted) unawaited(_run(_load));
  }

  @override
  void onWindowClose() async {
    if (_closing) return;
    _closing = true;
    try {
      await _stop();
      final window = WindowController.fromWindowId(kWindowId!);
      await window.setPreventClose(false);
      await window.close();
    } catch (error) {
      _closing = false;
      if (mounted) setState(() => _message = '未能关闭 SSH 窗口：$error');
    }
  }

  @override
  void dispose() {
    _closing = true;
    DesktopMultiWindow.removeListener(this);
    windowManager.removeListener(this);
    unawaited(_stop());
    _port.dispose();
    _user.dispose();
    super.dispose();
  }

  String get _destination =>
      '${_user.text.trim().isEmpty ? '' : '${_user.text.trim()}@'}127.0.0.1:$_localPort';

  Future<void> _openSsh() async {
    final peer = _peer!;
    final port = int.tryParse(_port.text.trim());
    if (port == null || port < 1 || port > 65535) {
      throw const FormatException('SSH 服务端口应为 1 到 65535。');
    }
    final user = _user.text.trim();
    if (user.isNotEmpty &&
        !RegExp(r'^[a-zA-Z0-9_.][a-zA-Z0-9_.-]*$').hasMatch(user)) {
      throw const FormatException('请填写 SSH 登录用户名，例如 tao。');
    }
    final existing = _tunnel;
    if (existing != null && bind.sessionGetCommonSync(
        sessionId: existing.sessionId, key: 'ssh-forward-active', param: '') != 'true') {
      await _stop();
    }
    if (_tunnel == null) {
      await ContactWorkspaceBridge.request('ssh-authorize', peer);
      if (!mounted || _closing) return;
      final preferred = int.tryParse(bind.mainGetPeerOptionSync(
              id: peer, key: 'ssh-listen-port-$port')) ??
          0;
      final ffi = FFI(null);
      try {
        ffi.start(peer, isPortForward: true, prepareSshForward: (session) {
          final raw = bind.sessionGetCommonSync(
              sessionId: session,
              key: 'prepare-ssh-forward',
              param: jsonEncode([peer, preferred, port]));
          final reply = raw == null || raw.isEmpty ? null : jsonDecode(raw);
          if (reply is! Map || reply['port'] is! int) {
            throw StateError('无法建立本机隧道，请确认 nearDesk 客户端已更新。');
          }
          _localPort = reply['port'] as int;
        });
        _tunnel = ffi;
      } catch (_) {
        _localPort = null;
        await ffi.close();
        rethrow;
      }
      bind.mainSetPeerOptionSync(
          id: peer, key: 'ssh-listen-port-$port', value: '$_localPort');
      bind.mainSetPeerOptionSync(id: peer, key: 'ssh-login-user', value: user);
      bind.mainSetPeerOptionSync(
          id: peer, key: 'ssh-service-port', value: '$port');
    }
    // Use an argument list so neither the shell nor the terminal interprets the login as a command.
    var program = 'wezterm';
    if (Platform.isWindows) {
      final root = Platform.environment['ProgramFiles'];
      if (root != null && File('$root/WezTerm/wezterm-gui.exe').existsSync()) {
        program = '$root/WezTerm/wezterm-gui.exe';
      }
    } else if (Platform.isMacOS &&
        File('/Applications/WezTerm.app/Contents/MacOS/wezterm').existsSync()) {
      program = '/Applications/WezTerm.app/Contents/MacOS/wezterm';
    }
    try {
      await Process.start(program, ['ssh', _destination],
          mode: ProcessStartMode.detached);
      _message = '已启动 WezTerm。登录结果请在 WezTerm 中查看。';
    } on ProcessException {
      _message = '未能启动 WezTerm。可在本机安装 WezTerm，或复制下方 SSH 命令到已有终端。';
    }
  }

  Future<void> _copy(String text) async {
    await Clipboard.setData(ClipboardData(text: text));
    if (mounted) setState(() => _message = '已复制到剪贴板。');
  }

  @override
  Widget build(BuildContext context) {
    final host = _host;
    final active = _tunnel != null;
    final locked = _busy || active;
    final paired = host?.canExchange == true;
    final canOpen = paired && !_busy && _nextHost == null;
    final windows = host?.platform.toLowerCase() == 'windows';
    final sshUser = _user.text.trim();
    final command =
        'ssh -p $_localPort ${sshUser.isEmpty ? '' : '$sshUser@'}127.0.0.1';
    return Scaffold(
        body: SafeArea(
            child: ListView(padding: const EdgeInsets.all(24), children: [
      const DeskSectionHeading(Icons.terminal_rounded, '远程终端',
          subtitle: '选择一台电脑，通过 WSL 或 SSH 打开终端。'),
      const SizedBox(height: 20),
      Row(children: [
        Expanded(
            child: DropdownButtonFormField<String>(
          value: host?.id,
          isExpanded: true,
          decoration: const InputDecoration(labelText: '远程电脑'),
          hint: Text(_hosts.isEmpty ? '请先在主页添加联系人' : '选择一台电脑'),
          items: [
            for (final h in _hosts)
              DropdownMenuItem(
                  value: h.id,
                  child: Text('${h.name} · ${h.id}',
                      overflow: TextOverflow.ellipsis))
          ],
          onChanged: locked ? null : (id) => setState(() => _select(id)),
        )),
        IconButton(
            tooltip: '刷新电脑列表',
            icon: const Icon(Icons.refresh),
            onPressed: locked ? null : () => _run(_load)),
      ]),
      if (_nextHost != null)
        Padding(
            padding: const EdgeInsets.only(top: 10),
            child: Text('当前隧道连接的是 ${host?.name ?? _peer}。关闭隧道后将切换到 ${_nextHost!.name}。')),
      if (host != null && !paired)
        Align(
            alignment: Alignment.centerLeft,
            child: TextButton(
                child: const Text('验证这台电脑'),
                onPressed: _busy
                    ? null
                    : () => _run(() async {
                          await ContactWorkspaceBridge.request(
                              'ssh-verify', host.id);
                          await _load();
                        }))),
      const SizedBox(height: 16),
      if (windows || host == null || host.platform.isEmpty) ...[
        const Text('WSL 终端', style: TextStyle(fontWeight: FontWeight.w600)),
        const Text('使用对方 Windows 已安装的默认 Linux 发行版，无需配置 IP 或 SSH 服务。'),
        Align(
            alignment: Alignment.centerLeft,
            child: FilledButton.icon(
                icon: const Icon(Icons.terminal),
                label: const Text('进入 WSL'),
                onPressed: !canOpen
                    ? null
                    : () => _run(() async {
                          await ContactWorkspaceBridge.request(
                              'open-wsl', host!.id);
                        }))),
        const Divider(height: 32),
      ],
      if (host != null)
        ContactSshService(key: ValueKey(host.id), host: host, enabled: canOpen && !active,
          option: widget.readPeerOption),
      const SizedBox(height: 12),
      ExpansionTile(title: const Text('本机端口转发'), children: [
      const Text('使用已有的 SSH 客户端',
          style: TextStyle(fontWeight: FontWeight.w600)),
      const Text('本机需安装 WezTerm，对方需开启 SSH 服务。要登录 WSL，请确认服务运行在目标发行版中。'),
      const SizedBox(height: 10),
      TextField(
          controller: _user,
          enabled: !locked && paired,
          decoration: const InputDecoration(
              labelText: 'SSH 用户名', hintText: '留空使用本机用户名')),
      ExpansionTile(title: const Text('连接选项'), children: [
        TextField(
            controller: _port,
            enabled: !locked && paired,
            keyboardType: TextInputType.number,
            decoration: const InputDecoration(
                labelText: '远端 SSH 服务端口', hintText: '22')),
        const Padding(
            padding: EdgeInsets.symmetric(vertical: 8),
            child: Text(
                'nearDesk 按连接码找到对方，并自动分配本机回环端口。127.0.0.1 指本机；对方无需虚拟局域网 IP。'
                '请确认对方允许 TCP 隧道，且 Windows 可以通过本机端口访问目标 SSH 服务。若 Windows 和 WSL 分别运行 SSH，请填 WSL 的端口，例如 2222。首次登录时核对目标主机的 SSH 指纹。')),
      ]),
      Wrap(spacing: 12, children: [
        FilledButton.icon(
            icon: const Icon(Icons.open_in_new),
            label: const Text('打开本机 SSH 隧道'),
            onPressed: canOpen ? () => _run(_openSsh) : null),
        if (active)
          TextButton(
              onPressed: _busy ? null : () => _run(_stop),
              child: const Text('关闭隧道')),
      ]),
      ]),
      if (_busy) const LinearProgressIndicator(),
      if (_message != null)
        Padding(
            padding: const EdgeInsets.symmetric(vertical: 10),
            child: Text(_message!)),
      if (active) ...[
        const Divider(),
        Text(
            '本机 127.0.0.1:$_localPort → ${host?.name ?? _peer} 的 127.0.0.1:${_port.text}。使用期间请保持本窗口打开。'),
        Wrap(spacing: 8, children: [
          TextButton(
              onPressed: () => _copy('wezterm ssh $_destination'),
              child: const Text('复制 WezTerm 命令')),
          TextButton(
              onPressed: () => _copy(command), child: const Text('复制 SSH 命令')),
        ]),
        ExpansionTile(title: const Text('使用 SSH 别名'), children: [
          const Text('将以下配置加入本机 ~/.ssh/config，隧道打开后运行 wezterm ssh office-wsl。'),
          SelectableText(
              'Host office-wsl\n    HostName 127.0.0.1\n    Port $_localPort${sshUser.isEmpty ? '' : '\n    User $sshUser'}'),
        ]),
      ],
    ])));
  }
}
