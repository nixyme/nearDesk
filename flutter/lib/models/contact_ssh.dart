import 'dart:convert';
import 'dart:io';

import 'platform_model.dart';

class ContactSshCommand {
  final String program;
  final List<String> args;
  ContactSshCommand(this.program, this.args);

  String get shellCommand {
    String quote(String arg) => Platform.isWindows
        ? "'${arg.replaceAll("'", "''")}'"
        : "'${arg.replaceAll("'", "'\"'\"'")}'";
    return '${Platform.isWindows ? '& ' : ''}${[
      program,
      ...args
    ].map(quote).join(' ')}';
  }
}

Map<String, dynamic>? publishedSshProfiles(String? raw) {
  if (raw == null || raw.isEmpty) return null; // Older peers provide no catalogue.
  final value = jsonDecode(raw);
  return value is Map ? Map<String, dynamic>.from(value) : <String, dynamic>{};
}

Future<Map<String, dynamic>?> refreshContactTerminals(String peer) async {
  final raw = await bind.mainGetCommon(key: 'contact-ssh-plan:${jsonEncode([peer, 'list-profiles', 'neardesk'])}');
  final result = jsonDecode(raw) as Map;
  if (result['error'] != null) throw StateError(result['error'].toString());
  return publishedSshProfiles(result['published'] as String?);
}

Future<ContactSshCommand> prepareContactSsh(
    String peer, String target, String route) async {
  final raw = await bind.mainGetCommon(
      key: 'contact-ssh-plan:${jsonEncode([peer, target, route])}');
  final plan = jsonDecode(raw) as Map;
  if (plan['error'] != null) throw StateError(plan['error'].toString());
  return ContactSshCommand(plan['program'] as String, [
    ...(plan['args'] as List).cast<String>(),
    ...(plan['command_prefix'] as List).cast<String>(),
  ]);
}

Future<String> launchContactSsh(String peer, String target, String route,
    {bool Function()? stillOpen}) async {
  final command = await prepareContactSsh(peer, target, route);
  if (stillOpen != null && !stillOpen()) return '';
  final root = Platform.environment['ProgramFiles'];
  final wez = Platform.isWindows &&
          root != null &&
          File('$root/WezTerm/wezterm-gui.exe').existsSync()
      ? '$root/WezTerm/wezterm-gui.exe'
      : 'wezterm';
  try {
    await Process.start(wez, ['start', '--', command.program, ...command.args],
        mode: ProcessStartMode.detached);
  } on ProcessException {
    if (!Platform.isWindows) rethrow;
    final system = Platform.environment['SystemRoot'];
    await Process.start(
        '$system/System32/conhost.exe', [command.program, ...command.args],
        mode: ProcessStartMode.detached);
  }
  return '已打开 SSH 终端。连接路径、身份验证和登录结果会显示在终端中。';
}
