import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:uuid/uuid.dart';

import 'platform_model.dart';

/// Data and folder-definition sessions share one admission decision per peer.
class FolderSyncAccess extends ChangeNotifier {
  static String _receipt(String peer, {String? expected, String? value}) =>
      bind.mainGetCommonSync(
          key: 'workspace-sync-access:${jsonEncode({
        'peer': peer,
        if (expected != null) 'expected': expected,
        if (value != null) 'value': value,
      })}');

  static final instance = FolderSyncAccess(
    revision: (peer) => bind.mainGetPeerOptionSync(
        id: peer, key: 'password-choice-revision'),
    available: (peer) =>
        bind.mainGetCommonSync(key: 'workspace-sync-has-credential:$peer') == 'Y',
    read: (peer) => _receipt(peer),
    write: (peer, value, expected) =>
        _receipt(peer, value: value, expected: expected),
  );

  final String Function(String peer) revision, read;
  final bool Function(String peer) available;
  final String Function(String peer, String value, String? expected) write;
  final _reasons = <String, String>{};
  final _checking = <String, FolderSyncAttempt>{};
  FolderSyncAccess({
    required this.revision,
    required this.available,
    required this.read,
    required this.write,
  });

  static const _missing = '待验证：请先为这台电脑保存可用的连接密码';
  static const _unavailable = '待验证：暂时无法读取或保存文件访问状态';
  static const _messages = {
    'input-password': '待验证：请验证这台电脑的连接密码',
    're-input-password': '待验证：这台电脑未接受已保存的密码',
    'input-2fa': '待验证：这台电脑需要两步验证',
    'wait-remote-accept-nook': '需要授权：这台电脑要求手动允许连接',
    'select-windows-session': '需要授权：请先选择要连接的 Windows 会话',
    'file-access-denied': '需要授权：请先允许这台电脑访问远端文件',
  };
  static const _permissionDenials = {
    'No permission of file transfer',
    "This operation is disabled in the contact's permissions",
    'Contact access is blocked on this computer',
    'Contact device identity could not be verified. Update both clients or verify the contact again.',
    'Your ID is blocked by the peer',
    'Your ip is blocked by the peer',
    'Connection not allowed',
    'Too many wrong attempts',
  };

  String? reasonFor(String peer) => _reasons[peer];

  void _show(String peer, String? reason) {
    if (_reasons[peer] == reason) return;
    if (reason == null) {
      _reasons.remove(peer);
    } else {
      _reasons[peer] = reason;
    }
    notifyListeners();
  }

  String? _reason(String peer, String raw, String current) {
    if (raw.isNotEmpty) {
      try {
        final marker = jsonDecode(raw);
        if (marker is! List || marker.length != 2) return _unavailable;
        if (marker[0] == current) return _messages[marker[1]] ?? _unavailable;
      } on FormatException {
        return _unavailable;
      }
    }
    return available(peer) ? null : _missing;
  }

  void refresh(String peer) => _show(peer, _reason(peer, read(peer), revision(peer)));

  void verified(String peer) {
    if (!available(peer)) return;
    // A late failure from a different Flutter engine must not undo this login.
    final marker = jsonEncode([null, const Uuid().v4()]);
    final actual = write(peer, marker, null);
    _show(peer, actual == marker ? null : _unavailable);
  }

  Future<FolderSyncAttempt> begin(String peer) async {
    while (_checking.containsKey(peer)) {
      await _checking[peer]!._released.future;
    }
    final current = revision(peer);
    final receipt = read(peer);
    final reason = _reason(peer, receipt, current);
    _show(peer, reason);
    if (reason != null) throw StateError(reason);
    final attempt = FolderSyncAttempt._(this, peer, current, receipt);
    _checking[peer] = attempt;
    return attempt;
  }
}

class FolderSyncAttempt {
  final FolderSyncAccess _access;
  final String peer, _revision, _receipt;
  final _released = Completer<void>();
  bool _closed = false;
  FolderSyncAttempt._(this._access, this.peer, this._revision, this._receipt);

  String? challenge(String type, {String? title, String? text}) {
    if (type == 'error' && title == 'Login Error' &&
        FolderSyncAccess._permissionDenials.contains(text)) {
      type = 'file-access-denied';
    }
    final reason = FolderSyncAccess._messages[type];
    if (reason == null) return null;
    try {
      if (!_closed && _access.revision(peer) == _revision) {
        final marker = jsonEncode([_revision, type]);
        final actual = _access.write(peer, marker, _receipt);
        _access._show(peer, _access._reason(peer, actual, _revision));
      }
    } finally {
      finish();
    }
    return reason;
  }

  // Native Windows can request a session selection after reporting peer_info.
  // Admit the next job while keeping this session's challenge receipt active.
  void authenticated() {
    if (_released.isCompleted) return;
    _access._checking.remove(peer);
    _released.complete();
  }

  void finish() {
    _closed = true;
    authenticated();
  }
}
