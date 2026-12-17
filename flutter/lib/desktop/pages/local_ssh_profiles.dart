import 'dart:convert';

import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';
import '../../models/platform_model.dart';

const _option = 'ssh-host-profiles';

class LocalSshProfiles extends StatefulWidget {
  const LocalSshProfiles(
      {this.read = _read,
      this.write = _write,
      this.showTitle = true,
      super.key});
  final Future<String> Function() read;
  final Future<void> Function(String) write;
  final bool showTitle;

  static Future<String> _read() => bind.mainGetCommon(key: 'local-ssh-profiles');
  static Future<void> _write(String value) async {
    await bind.mainSetOption(key: _option, value: value);
    if (await _read() != value) throw StateError('保存未生效，请重试');
  }

  @override
  State<LocalSshProfiles> createState() => _LocalSshProfilesState();
}

class _LocalSshProfilesState extends State<LocalSshProfiles> {
  final _form = GlobalKey<FormState>();
  final _windowsUser = TextEditingController(), _windowsPort = TextEditingController(text: '22');
  final _linuxUser = TextEditingController(), _linuxPort = TextEditingController(text: '2222');
  final _distribution = TextEditingController();
  bool _windows = false, _wsl = false, _ready = false, _saving = false;
  bool _ca = false;
  bool? _passwordOff;
  String _mode = 'direct';
  String? _message;

  @override
  void initState() { super.initState(); _load(); }

  Future<void> _load() async {
    try {
      final raw = await widget.read();
      if (!mounted) return;
      final data = raw.isEmpty ? const {} : jsonDecode(raw) as Map;
      final win = data['windows'] as Map?, wsl = data['wsl'] as Map?;
      _windows = win != null;
      _wsl = wsl != null;
      _windowsUser.text = win?['user'] ?? '';
      _windowsPort.text = '${win?['port'] ?? 22}';
      _linuxUser.text = wsl?['user'] ?? '';
      _linuxPort.text = '${wsl?['port'] ?? 2222}';
      _distribution.text = wsl?['distribution'] ?? '';
      _mode = wsl?['mode'] ?? 'direct';
      await _refreshStatus();
      setState(() { _ready = true; _message = null; });
    } catch (error) {
      if (mounted) setState(() => _message = '读取终端设置失败：$error');
    }
  }

  @override
  void dispose() {
    for (final controller in [_windowsUser, _windowsPort, _linuxUser, _linuxPort, _distribution]) {
      controller.dispose();
    }
    super.dispose();
  }

  Future<void> _save() async {
    if (_saving || !_form.currentState!.validate()) return;
    if (_wsl && _mode == 'windows' && !_windows) {
      setState(() => _message = '请先配置 Windows SSH，或改用 WSL 的 SSH 服务。');
      return;
    }
    setState(() { _saving = true; _message = null; });
    try {
      await widget.write(jsonEncode({
        'windows': _windows ? {'user': _windowsUser.text.trim(), 'port': int.parse(_windowsPort.text.trim())} : null,
        'wsl': _wsl ? {'mode': _mode, 'distribution': _distribution.text.trim(),
          if (_mode == 'direct') ...{'user': _linuxUser.text.trim(), 'port': int.parse(_linuxPort.text.trim())}} : null,
      }));
      await _refreshStatus();
      if (mounted) setState(() => _message = '已保存，正在应用本机 SSH 设置（约 10 秒内生效）。');
    } catch (error) {
      if (mounted) setState(() => _message = '保存失败：$error');
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  Future<void> _refreshStatus() async {
    try {
      final raw = await bind.mainGetCommon(key: 'local-ssh-status');
      final state = raw.isEmpty ? const {} : jsonDecode(raw) as Map;
      _ca = state['ca'] == true;
      _passwordOff = state['password_off'] as bool?;
    } catch (_) {
      _ca = false;
      _passwordOff = null;
    }
  }

  String _statusText() {
    if (!_windows) return '状态：本机未提供终端';
    if (!_ca) return '状态：正在准备本机 SSH（约 10 秒）…';
    if (_passwordOff == true) return '证书登录 · 密码登录已关闭 · 仅已配对设备可连';
    return '本机 SSH 仍允许密码登录，保存后会自动关闭';
  }

  Widget _statusBadge(BuildContext context) {
    final p = DeskPalette.of(context);
    final ok = _windows && _ca && _passwordOff == true;
    final warning = _windows && _ca && _passwordOff != true;
    final color = ok
        ? p.success
        : warning
            ? p.amber
            : p.muted;
    final bg = ok
        ? p.successSoft
        : warning
            ? p.warningSurface
            : p.inset;
    return DeskStatusBadge(
      label: _statusText(),
      color: color,
      backgroundColor: bg,
      showDot: _windows,
      fontSize: 12,
    );
  }

  Widget _providerPanel(
    BuildContext context, {
    required String title,
    required bool value,
    required ValueChanged<bool> onChanged,
    Widget? details,
  }) {
    final p = DeskPalette.of(context);
    return Container(
      decoration: BoxDecoration(
        color: p.surfaceAlt,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: p.border),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          SwitchListTile.adaptive(
            dense: true,
            contentPadding:
                const EdgeInsets.symmetric(horizontal: 14, vertical: 0),
            title: Text(
              title,
              style: TextStyle(
                  color: p.text, fontSize: 13.5, fontWeight: FontWeight.w600),
            ),
            value: value,
            onChanged: onChanged,
          ),
          if (value && details != null) ...[
            Divider(height: 1, color: p.border),
            Padding(
              padding: const EdgeInsets.fromLTRB(14, 10, 14, 12),
              child: details,
            ),
          ],
        ],
      ),
    );
  }

  Widget _login(String environment, TextEditingController user, TextEditingController port) =>
      Wrap(spacing: 12, runSpacing: 10, children: [
        SizedBox(width: 220, child: TextFormField(controller: user,
            decoration: InputDecoration(labelText: '$environment 用户名'),
            validator: (text) {
              final value = text?.trim() ?? '';
              return value.isEmpty || value.startsWith('-') || utf8.encode(value).length > 256 ||
                  value.runes.any((c) => c < 32 || (c >= 127 && c <= 159)) ? '请输入有效的用户名' : null;
            })),
        SizedBox(width: 130, child: TextFormField(controller: port,
            keyboardType: TextInputType.number, decoration: InputDecoration(labelText: '$environment 端口'),
            validator: (text) {
              final value = int.tryParse(text?.trim() ?? '') ?? 0;
              return value < 1 || value > 65535 ? '请输入 1–65535' : null;
            })),
      ]);

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    final isError = _message != null &&
        (_message!.contains('失败') || _message!.contains('请先'));
    return Form(
        key: _form,
        child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              if (widget.showTitle) ...[
                const DeskSectionHeading(Icons.terminal, '远程终端'),
                const SizedBox(height: 6),
              ],
              Text(
                '开启后只有已配对设备能连：证书登录，密码登录会自动关闭。保存后自动生效，无需重启。',
                style: TextStyle(color: p.muted, fontSize: 12.5, height: 1.5),
              ),
              if (_ready)
                Padding(
                  padding: const EdgeInsets.only(top: 8),
                  child: Align(
                    alignment: Alignment.centerLeft,
                    child: _statusBadge(context),
                  ),
                ),
              if (!_ready && _message == null)
                const Padding(
                  padding: EdgeInsets.only(top: 10),
                  child: LinearProgressIndicator(minHeight: 2),
                ),
              if (_ready)
                AbsorbPointer(
                    absorbing: _saving,
                    child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          const SizedBox(height: 10),
                          _providerPanel(
                            context,
                            title: '提供 Windows SSH 终端',
                            value: _windows,
                            onChanged: (v) => setState(() {
                              _windows = v;
                              _message = null;
                            }),
                            details: _login(
                                'Windows', _windowsUser, _windowsPort),
                          ),
                          const SizedBox(height: 8),
                          _providerPanel(
                            context,
                            title: '提供 WSL 终端',
                            value: _wsl,
                            onChanged: (v) => setState(() {
                              _wsl = v;
                              _message = null;
                            }),
                            details: Column(
                              crossAxisAlignment: CrossAxisAlignment.stretch,
                              children: [
                                DropdownButtonFormField<String>(
                                    value: _mode,
                                    isExpanded: true,
                                    decoration: const InputDecoration(
                                        labelText: 'WSL 访问方式'),
                                    items: const [
                                      DropdownMenuItem(
                                          value: 'direct',
                                          child: Text('连接 WSL 的 SSH 服务')),
                                      DropdownMenuItem(
                                          value: 'windows',
                                          child: Text('通过 Windows SSH 进入 WSL')),
                                    ],
                                    onChanged: (v) =>
                                        setState(() => _mode = v!)),
                                const SizedBox(height: 10),
                                TextFormField(
                                    controller: _distribution,
                                    decoration: const InputDecoration(
                                        labelText: '发行版名称',
                                        hintText: '留空使用默认发行版'),
                                    validator: (text) {
                                      final value = text?.trim() ?? '';
                                      return value.isEmpty ||
                                              RegExp(r'^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$')
                                                  .hasMatch(value)
                                          ? null
                                          : '名称可使用字母、数字、点、下划线和短横线';
                                    }),
                                if (_mode == 'direct') ...[
                                  const SizedBox(height: 10),
                                  _login('WSL', _linuxUser, _linuxPort),
                                ],
                              ],
                            ),
                          ),
                          const SizedBox(height: 12),
                          Align(
                            alignment: Alignment.centerLeft,
                            child: FilledButton(
                                onPressed: _saving ? null : _save,
                                child: Text(_saving ? '保存中…' : '保存终端设置')),
                          ),
                        ])),
              if (_message != null)
                Padding(
                  padding: const EdgeInsets.only(top: 10),
                  child: Container(
                    padding:
                        const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
                    decoration: BoxDecoration(
                      color: isError ? p.dangerSoft : p.inset,
                      borderRadius: BorderRadius.circular(8),
                      border: Border.all(
                          color: isError
                              ? p.danger.withOpacity(0.3)
                              : p.border),
                    ),
                    child: Text(
                      _message!,
                      style: TextStyle(
                        color: isError
                            ? Theme.of(context).colorScheme.error
                            : p.text,
                        fontSize: 12.5,
                      ),
                    ),
                  ),
                ),
              if (!_ready && _message != null)
                Padding(
                  padding: const EdgeInsets.only(top: 8),
                  child: Align(
                    alignment: Alignment.centerLeft,
                    child: OutlinedButton(
                        onPressed: _load, child: const Text('重新读取')),
                  ),
                ),
            ]));
  }
}
