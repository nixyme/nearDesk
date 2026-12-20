import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:path/path.dart' as path;
import 'package:url_launcher/url_launcher.dart';
import 'platform_model.dart';

/// Use the same resolved directory as incoming quick transfers on this computer.
Future<void> openReceivedFilesDirectory() => _receivedFilesOpener.open();

/// Resolve the authoritative local folder for a received conversation entry.
/// The receiver records the final path after collision handling, so the UI never
/// guesses from the displayed filename.
Future<String> conversationAttachmentFolder(String peer, String entryId) async {
  final raw = await bind.mainGetCommon(
      key: 'conversation-attachment-folder:${jsonEncode([peer, entryId])}');
  final value = jsonDecode(raw);
  if (value is! Map || value['ok'] != true || value['path'] is! String) {
    final error = value is Map ? value['error']?.toString() : null;
    throw FileSystemException(error ?? '接收文件的实际路径不可用，请打开本机接收目录');
  }
  final folder = value['path'] as String;
  if (folder.isEmpty || !path.isAbsolute(folder)) {
    throw const FileSystemException('接收文件夹路径无效，请打开本机接收目录');
  }
  return folder;
}

final _receivedFilesOpener = ReceivedFilesOpener(
  resolve: () => bind.mainGetCommon(key: 'quick-inbox-directory'),
  prepare: (directory) async => Directory(directory).create(recursive: true),
  launch: openWorkspaceDirectory,
);

Future<void> openWorkspaceDirectory(String directory) async {
  if (Platform.isWindows) {
    // Explorer takes shell paths, while a Rust canonical path can carry a
    // Win32 device prefix. Preserve UNC shares when removing that prefix.
    var shellPath = directory;
    if (directory.startsWith(r'\\?\UNC\')) {
      shellPath = r'\\' + directory.substring(8);
    } else if (directory.startsWith(r'\\?\') &&
        RegExp(r'^[a-zA-Z]:\\').hasMatch(directory.substring(4))) {
      shellPath = directory.substring(4);
    }
    await Process.start(
        path.join(
            Platform.environment['WINDIR'] ?? r'C:\Windows', 'explorer.exe'),
        [shellPath],
        mode: ProcessStartMode.detached);
  } else if (!await launchUrl(Uri.directory(directory))) {
    throw FileSystemException('无法打开目录', directory);
  }
}

class ReceivedFilesOpener {
  final Future<String> Function() resolve;
  final Future<void> Function(String) prepare, launch;
  final Duration timeout;
  Future<void>? _pending;
  ReceivedFilesOpener(
      {required this.resolve,
      required this.prepare,
      required this.launch,
      this.timeout = const Duration(seconds: 10)});

  Future<void> open() =>
      _pending ??= _open().whenComplete(() => _pending = null);

  Future<void> _open() async {
    try {
      final directory = await resolve().timeout(timeout);
      if (directory.isEmpty || !path.isAbsolute(directory)) {
        throw const FileSystemException('接收目录无效，请在文件设置中重新选择');
      }
      await prepare(directory).timeout(timeout);
      await launch(directory).timeout(timeout);
    } on TimeoutException {
      throw const FileSystemException('打开接收目录超时，请检查目录是否可访问后重试');
    }
  }
}
