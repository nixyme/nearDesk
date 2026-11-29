import 'dart:async';
import 'dart:convert';

import 'package:flutter_hbb/common.dart' show SessionID;
import 'folder_sync_model.dart' show FolderSyncRun;
import 'platform_model.dart';

bool contactReleaseEnabled() {
  try {
    return bind.mainGetCommonSync(key: 'contact-release-enabled') == 'Y';
  } catch (_) {
    return false;
  }
}

String contactReleaseVersion(dynamic additions) {
  if (additions is! String || additions.isEmpty) return '';
  try {
    final data = jsonDecode(additions);
    final version = data is Map ? data['neardesk-release-version'] : null;
    return version is String && version.length <= 64 ? version : '';
  } on FormatException {
    return '';
  }
}

final contactReleaseChecks = ContactReleaseChecks();

/// A real login carries the other computer's running version. Reuse it before
/// opening another connection, including a login made for ordinary file sync.
class ContactReleaseChecks {
  final bool Function() enabled;
  final Future<String> Function() localVersion;
  final Future<String?> Function(SessionID) exchange;
  final _seen = <String, ({String version, DateTime until})>{};
  final _busy = <String>{};
  Future<String>? _localVersion;

  ContactReleaseChecks({this.enabled = contactReleaseEnabled,
      Future<String> Function()? localVersion, Future<String?> Function(SessionID)? exchange})
      : localVersion = localVersion ?? (() => bind.mainGetVersion()),
        exchange = exchange ?? ((session) => bind.sessionGetCommon(
            sessionId: session, key: 'contact-release-pull', param: ''));

  bool recent(String peer) => _seen[peer]?.until.isAfter(DateTime.now()) ?? false;

  Future<void> checkContact(String peer, String version, SessionID session) async {
    if (!enabled() || version.isEmpty) return;
    try {
      if (await bind.mainPeerHasPassword(id: peer)) await check(peer, version, session);
    } catch (_) {
      // A contact check must never interfere with a manual file session.
    }
  }

  Future<Map<String, dynamic>> check(String peer, String version, SessionID session) async {
    if (!enabled()) return {'state': 'disabled'};
    if (_seen[peer]?.version == version && recent(peer)) return {'state': 'recent'};
    if (!_busy.add(peer)) return {'state': 'busy'};
    try {
      final local = await (_localVersion ??= localVersion());
      final Map<String, dynamic> result;
      if (version.isEmpty || version == local) {
        result = {'state': version.isEmpty ? 'incompatible' : 'current'};
      } else {
        final raw = await exchange(session);
        final value = raw == null || raw.isEmpty ? null : jsonDecode(raw);
        result = value is Map<String, dynamic> ? value : {'state': 'retry'};
      }
      final delay = _checkCompleted(result)
          ? const Duration(minutes: 2) : const Duration(seconds: 30);
      _seen[peer] = (version: version, until: DateTime.now().add(delay));
      return result;
    } catch (_) {
      _localVersion = null;
      return {'state': 'retry'};
    } finally {
      _busy.remove(peer);
    }
  }
}

bool _checkCompleted(Map<String, dynamic> result) =>
    result['state'] != 'retry' && result['error'] == null && result['state'] != null;

/// Periodically check verified contacts which do not already have a recent file
/// session. An online transition makes a previously offline peer eligible immediately.
class ContactReleaseScheduler {
  final bool Function() enabled;
  final bool Function(String) recent;
  final FolderSyncRun Function(String) open;
  final DateTime Function() now;
  final _next = <String, DateTime>{};
  final _failures = <String, int>{};
  Set<String> _offline = {};
  DateTime? _lastConnection;
  FolderSyncRun? _active;
  bool _disposed = false;

  ContactReleaseScheduler({required this.enabled, required this.recent,
      required this.open, DateTime Function()? now}) : now = now ?? DateTime.now;

  void refresh(Map<String, bool?> verifiedWindowsContacts) {
    if (_disposed) return;
    if (!enabled()) {
      _active?.cancel();
      return;
    }
    final current = now();
    _next.removeWhere((peer, _) => !verifiedWindowsContacts.containsKey(peer));
    _failures.removeWhere((peer, _) => !verifiedWindowsContacts.containsKey(peer));
    for (final peer in _offline) {
      if (verifiedWindowsContacts[peer] == true) _next.remove(peer);
    }
    _offline = {for (final c in verifiedWindowsContacts.entries)
      if (c.value == false) c.key};
    if (_active != null) return;
    if (_lastConnection?.add(const Duration(seconds: 3)).isAfter(current) ?? false) return;
    final eligible = verifiedWindowsContacts.entries.where((c) =>
        c.value != false && !recent(c.key) && !(_next[c.key]?.isAfter(current) ?? false));
    final candidate = eligible.where((c) => c.value == true).firstOrNull ?? eligible.firstOrNull;
    if (candidate != null) {
      _lastConnection = current;
      unawaited(_check(candidate.key));
    }
  }

  Future<void> _check(String peer) async {
    var completed = false;
    try {
      final run = _active = open(peer);
      completed = _checkCompleted(await run.result);
    } catch (_) {
      // The silent file-session handler retains any authentication challenge.
    } finally {
      _active = null;
      if (!_disposed) {
        if (completed) {
          _failures.remove(peer);
          _next[peer] = now().add(const Duration(minutes: 2));
        } else {
          final failures = ((_failures[peer] ?? 0) + 1).clamp(1, 5).toInt();
          _failures[peer] = failures;
          _next[peer] = now().add(Duration(seconds: 30 << (failures - 1)));
        }
      }
    }
  }

  void dispose() {
    _disposed = true;
    _active?.cancel();
  }
}
