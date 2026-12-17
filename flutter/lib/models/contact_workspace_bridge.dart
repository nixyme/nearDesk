import 'dart:async';
import 'dart:io';
import 'package:path/path.dart' as path;
import 'package:desktop_multi_window/desktop_multi_window.dart';

const contactWorkspaceMethod = 'neardesk-contact-workspace';
const contactChangedMethod = 'neardesk-contact-changed';

Stream<FileSystemEvent> contactHistoryChanges(String file) {
  final prefix = file.endsWith('.conversation.jsonl')
      ? file.substring(0, file.length - '.conversation.jsonl'.length) : null;
  bool matches(String candidate) => path.equals(candidate, file) || (prefix != null &&
      (path.equals(candidate, '$prefix.events.jsonl') || path.equals(candidate, '$prefix.toml')));
  return File(file).parent.watch().where((event) => matches(event.path) ||
      (event is FileSystemMoveEvent && event.destination != null && matches(event.destination!)));
}

/// One owner in the main window keeps file transfers alive when a conversation
/// closes. Other windows only request actions and read snapshots.
class ContactWorkspaceBridge {
  static Future<dynamic> Function(Map<String, dynamic>)? handler;
  static final _changes = StreamController<String>.broadcast(sync: true);
  static Stream<String> get changes => _changes.stream;

  static void notifyLocal(String peer) => _changes.add(peer);

  static Future<void> notifyChanged(String peer, int? windowId) async {
    notifyLocal(peer);
    if (windowId == null) return;
    try {
      await DesktopMultiWindow.invokeMethod(windowId, contactChangedMethod, peer);
    } catch (_) {
      // A detached conversation can close between the lookup and delivery.
    }
  }

  static Future<dynamic> dispatch(dynamic arguments) async {
    final current = handler;
    if (current == null) return {'error': '主窗口尚未就绪，请稍后重试'};
    try {
      return await current(Map<String, dynamic>.from(arguments as Map));
    } catch (error) {
      return {'error': error.toString()};
    }
  }

  static Future<Map<String, dynamic>> request(String action, String peer,
      [Map<String, dynamic> values = const {}]) async {
    final request = {'action': action, 'peer': peer, ...values};
    final response = handler != null
        ? await dispatch(request)
        : await DesktopMultiWindow.invokeMethod(0, contactWorkspaceMethod, request);
    final result = Map<String, dynamic>.from(response as Map);
    if (result['error'] != null) {
      throw ContactRequestException(result['error'].toString());
    }
    return result;
  }
}

class ContactRequestException implements Exception {
  final String message;
  const ContactRequestException(this.message);
  @override
  String toString() => message;
}
