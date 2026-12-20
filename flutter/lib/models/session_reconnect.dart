import 'dart:async';
import 'dart:math';

String? directErrorMessage(Object? category) => const {
  'peer_unavailable': '暂时找不到对方电脑。请确认对方已开机，并核对连接码。',
  'credentials': '对方未允许本次访问。请核对连接密码或联系对方确认权限。',
  'local_network': '本机网络已断开。恢复网络连接后可以重试。',
  'direct_path': '当前网络无法在两台电脑之间建立直连。网络变化后可以重试。',
  'contact_service': '暂时无法联系到对方。请确认两端网络可用后重试。',
  'interrupted': '和对方电脑的连接已中断，可以重新连接。',
}[category];

/// A fresh rendezvous can return a different public endpoint after a network change.
bool isTransientDirectConnectionError(String type, String title, String text) {
  const oldPrefix =
      'No direct connection could be established; nearDesk does not use relays: ';
  final prefix = text.startsWith(oldPrefix)
      ? oldPrefix
      : 'No direct connection could be established: ';
  if (type != 'error' || title != 'Connection Error') {
    return false;
  }
  const rendezvous = 'Failed to connect via rendezvous server';
  if (text == rendezvous || text == '$rendezvous: Please try later') {
    return true;
  }
  if (!text.startsWith(prefix)) return false;
  var reason = text.substring(prefix.length);
  const iceTimeout =
      'WebRTC failed: WebRTC wait_connected timeout; fallback failed: ';
  if (reason.startsWith(iceTimeout)) {
    reason = reason.substring(iceTimeout.length);
  }
  return reason.startsWith('Failed to connect to ') ||
      reason.startsWith('UDP candidate search timed out:') ||
      reason == 'No direct transport available' ||
      reason == 'no direct path was found within the budget' ||
      (reason.startsWith('no nearLink path to ') &&
          reason.contains(' within '));
}

class SessionReconnect {
  Timer? _timer;
  int _seconds = 1;
  int get delaySeconds => _seconds;

  void schedule(void Function() reconnect) {
    cancel();
    _timer = Timer(Duration(seconds: _seconds), () {
      _timer = null;
      _seconds = min(_seconds * 2, 30);
      reconnect();
    });
  }

  void cancel() {
    _timer?.cancel();
    _timer = null;
  }

  void reset() {
    cancel();
    _seconds = 1;
  }
}

/// Folder sync may renegotiate once before login. A transfer is never replayed.
class FolderSyncLoginRetry {
  final _delay = SessionReconnect();
  bool _used = false;

  bool handle(Map<String, dynamic> event, void Function() reconnect) {
    final type = event['type'];
    if (type == 'input-password' ||
        type == 're-input-password' ||
        type == 'input-2fa' ||
        type == 'wait-remote-accept-nook') {
      finish();
    }
    if (_used ||
        !isTransientDirectConnectionError(
            type?.toString() ?? '',
            event['title']?.toString() ?? '',
            event['text']?.toString() ?? '')) {
      return false;
    }
    _used = true;
    _delay.schedule(reconnect);
    return true;
  }

  void finish() {
    _used = true;
    _delay.cancel();
  }
}
