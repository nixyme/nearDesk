import 'session_reconnect.dart';

/// One launch may switch transports only before the native session reaches login.
class ContactSshFallback {
  bool _used = false;
  bool _cancelled = false;
  bool get cancelled => _cancelled;

  void finish() {
    _cancelled = true;
  }

  bool take(Map<String, dynamic> event) {
    if (_used || _cancelled) return false;
    final type = event['type']?.toString() ?? '';
    final title = event['title']?.toString() ?? '';
    final text = event['text']?.toString() ?? '';
    if (isTransientDirectConnectionError(type, title, text) ||
        (type == 'error' &&
            title == 'Connection Error' &&
            const {'Remote desktop is offline', 'Connection timed out'}
                .contains(text))) {
      _used = true;
      return true;
    }
    if (type != 'connecting') finish();
    return false;
  }
}
