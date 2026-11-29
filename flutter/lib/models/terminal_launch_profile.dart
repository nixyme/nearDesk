import 'package:flutter/foundation.dart';

enum TerminalEnvironment { wsl, windowsSsh }

@immutable
class TerminalLaunchProfile {
  final TerminalEnvironment environment;
  final String distribution, user;
  final int port;
  final bool contactFallback;
  const TerminalLaunchProfile.wsl({this.distribution = '', this.user = '', this.contactFallback = false})
      : environment = TerminalEnvironment.wsl,
        port = 22;
  const TerminalLaunchProfile.windowsSsh({required this.user, this.port = 22})
      : environment = TerminalEnvironment.windowsSsh,
        contactFallback = false,
        distribution = '';

  String get label => environment == TerminalEnvironment.wsl
      ? (distribution.isEmpty ? 'WSL' : 'WSL · $distribution')
      : 'Windows SSH';

  Map<String, dynamic> toJson() => environment == TerminalEnvironment.wsl
      ? {'kind': 'wsl', 'distribution': distribution, 'user': user}
      : {'kind': 'windows-ssh', 'user': user, 'port': port};
}

String? terminalNameError(String? raw, {bool required = false}) {
  final value = raw?.trim() ?? '';
  if (required && value.isEmpty) return '请输入 Windows 用户名';
  if (value.length > 256 ||
      value.startsWith('-') ||
      value.runes.any((r) => r < 32 || (r >= 127 && r <= 159))) {
    return '名称无效';
  }
  return null;
}
