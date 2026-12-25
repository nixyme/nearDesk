import 'package:flutter/foundation.dart';

String? contactConnectionCode(String input) {
  final address = input.trim();
  if (address.contains('.') || address.contains(':')) {
    final literal = address.startsWith('[') && address.endsWith(']')
        ? address.substring(1, address.length - 1)
        : address;
    if (literal.contains(':')) {
      try {
        Uri.parseIPv6Address(literal);
        return literal;
      } on FormatException {
        return null;
      }
    }
    try {
      Uri.parseIPv4Address(address);
      return address;
    } on FormatException {
      return null;
    }
  }
  final code = input.replaceAll(' ', '').trim();
  return RegExp(r'^[A-Za-z0-9][A-Za-z0-9_-]{5,63}$').hasMatch(code) ? code : null;
}

enum WorkspaceAction { desktop, files, terminal }

@immutable
class WorkspaceHost {
  final String id, name, hostname, addresses, platform;
  final bool? online;
  final bool favorite, requiresVerification, hasSavedConnection;
  final String standbyTransport;
  const WorkspaceHost(
      {required this.id,
      required this.name,
      this.hostname = '',
      this.addresses = '',
      this.platform = '',
      this.online,
      this.favorite = false,
      this.hasSavedConnection = false,
      this.standbyTransport = '',
      this.requiresVerification = false});

  bool get canExchange => !requiresVerification;

  WorkspaceHost withOnline(bool? value) => WorkspaceHost(
        id: id,
        name: name,
        hostname: hostname,
        addresses: addresses,
        platform: platform,
        online: value,
        favorite: favorite,
        hasSavedConnection: hasSavedConnection,
        standbyTransport: standbyTransport,
        requiresVerification: requiresVerification,
      );

  bool matches(String query) => [id, name, hostname, addresses, platform]
      .any((value) => value.toLowerCase().contains(query.trim().toLowerCase()));
  String get address => addresses
      .split(',')
      .map((s) => s.trim())
      .firstWhere((s) => s.isNotEmpty, orElse: () => '尚无 IP 记录');
  String get status => standbyTransport.isNotEmpty ? '连接就绪' : online == true
      ? '在线'
      : online == false
          ? '离线'
          : '待确认';
}

String workspaceActionLabel(WorkspaceAction action) => switch (action) {
      WorkspaceAction.desktop => '远程桌面',
      WorkspaceAction.files => '文件管理',
      WorkspaceAction.terminal => '远程终端',
    };

/// Online replies are snapshots, not a guarantee that a host stays reachable.
class WorkspacePresence {
  static const maxAge = Duration(seconds: 45);
  static const _batchSize = 100;
  final _clock = Stopwatch()..start();
  final Duration Function()? elapsed;
  final _states = <String, ({bool online, Duration checkedAt})>{};
  String? _lastQueried;
  WorkspacePresence({this.elapsed});

  Duration get _now => elapsed?.call() ?? _clock.elapsed;

  List<String> nextQuery(List<WorkspaceHost> hosts) {
    final start = _lastQueried == null
        ? 0
        : hosts.indexWhere((h) => h.id == _lastQueried) + 1;
    final ids = hosts.skip(start < hosts.length ? start : 0)
        .take(_batchSize).map((h) => h.id).toList();
    _lastQueried = ids.isEmpty || ids.last == hosts.last.id ? null : ids.last;
    return ids;
  }

  void record(String id, bool online) {
    _states[id] = (online: online, checkedAt: _now);
  }

  bool? status(String id) {
    final state = _states[id];
    if (state == null || _now - state.checkedAt >= maxAge) return null;
    return state.online;
  }

  void retain(Set<String> ids) =>
      _states.removeWhere((id, _) => !ids.contains(id));
}
