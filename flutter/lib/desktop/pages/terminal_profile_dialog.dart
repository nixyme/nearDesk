import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';
import '../../models/terminal_launch_profile.dart';

Future<TerminalLaunchProfile?> showTerminalProfileDialog(
        BuildContext context) =>
    showDialog<TerminalLaunchProfile>(
        context: context, builder: (_) => const TerminalProfileDialog());

class TerminalProfileDialog extends StatefulWidget {
  const TerminalProfileDialog({super.key});
  @override
  State<TerminalProfileDialog> createState() => _TerminalProfileDialogState();
}

class _TerminalProfileDialogState extends State<TerminalProfileDialog> {
  final _form = GlobalKey<FormState>();
  final _distribution = TextEditingController();
  final _wslUser = TextEditingController();
  final _sshUser = TextEditingController();
  final _port = TextEditingController(text: '22');
  TerminalEnvironment _environment = TerminalEnvironment.wsl;

  @override
  void dispose() {
    for (final field in [_distribution, _wslUser, _sshUser, _port]) {
      field.dispose();
    }
    super.dispose();
  }

  void _open() {
    if (!_form.currentState!.validate()) return;
    Navigator.pop(
        context,
        _environment == TerminalEnvironment.wsl
            ? TerminalLaunchProfile.wsl(
                distribution: _distribution.text.trim(),
                user: _wslUser.text.trim())
            : TerminalLaunchProfile.windowsSsh(
                user: _sshUser.text.trim(),
                port: int.parse(_port.text.trim())));
  }

  @override
  Widget build(BuildContext context) => Theme(
      data: DeskTokens.theme(Theme.of(context)),
      child: AlertDialog(
        title: const DeskSectionHeading(Icons.terminal_rounded, '新建远程终端'),
        content: SizedBox(
            width: 440,
            child: SingleChildScrollView(
                child: Form(
                    key: _form,
                    child: Column(mainAxisSize: MainAxisSize.min, children: [
                      DropdownButtonFormField<TerminalEnvironment>(
                          key: const ValueKey('terminal-environment'),
                          value: _environment,
                          decoration: const InputDecoration(labelText: '运行环境'),
                          items: const [
                            DropdownMenuItem(
                                value: TerminalEnvironment.wsl,
                                child: Text('WSL')),
                            DropdownMenuItem(
                                value: TerminalEnvironment.windowsSsh,
                                child: Text('Windows SSH')),
                          ],
                          onChanged: (value) {
                            if (value != null) {
                              setState(() => _environment = value);
                            }
                          }),
                      const SizedBox(height: 18),
                      if (_environment == TerminalEnvironment.wsl) ...[
                        const Text('进入对方电脑的 WSL，使用该 Windows 用户已安装的发行版。',
                            style: TextStyle(fontSize: 12, height: 1.6)),
                        const SizedBox(height: 16),
                        TextFormField(
                            key: const ValueKey('terminal-wsl-distribution'),
                            controller: _distribution,
                            validator: terminalNameError,
                            decoration: const InputDecoration(
                                labelText: '发行版（可选）',
                                hintText: '例如 Ubuntu-24.04；留空使用默认发行版')),
                        const SizedBox(height: 16),
                        TextFormField(
                            key: const ValueKey('terminal-wsl-user'),
                            controller: _wslUser,
                            validator: terminalNameError,
                            decoration: const InputDecoration(
                                labelText: 'Linux 用户（可选）',
                                hintText: '留空使用发行版默认用户')),
                      ] else ...[
                        const Text(
                            '连接对方 Windows 的 SSH 服务。对方需已启用 SSH；密码或密钥认证在终端内完成。',
                            style: TextStyle(fontSize: 12, height: 1.6)),
                        const SizedBox(height: 16),
                        TextFormField(
                            key: const ValueKey('terminal-ssh-user'),
                            controller: _sshUser,
                            validator: (value) =>
                                terminalNameError(value, required: true),
                            decoration: const InputDecoration(
                                labelText: 'Windows 用户名')),
                        const SizedBox(height: 16),
                        TextFormField(
                            key: const ValueKey('terminal-ssh-port'),
                            controller: _port,
                            keyboardType: TextInputType.number,
                            validator: (value) {
                              final port = int.tryParse(value?.trim() ?? '');
                              return port == null || port < 1 || port > 65535
                                  ? '请输入 1–65535 的端口'
                                  : null;
                            },
                            decoration:
                                const InputDecoration(labelText: 'SSH 端口')),
                      ],
                    ])))),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(context), child: const Text('取消')),
          FilledButton(
              key: const ValueKey('terminal-profile-open'),
              onPressed: _open,
              child: const Text('新建终端')),
        ],
      ));
}
