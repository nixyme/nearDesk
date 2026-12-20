/// The active session's negotiated transport. A missing family is unknown.
class ConnectionPath {
  const ConnectionPath(this.streamType, {required this.direct});

  final String streamType;
  final bool? direct;

  String? get family {
    if (streamType.endsWith('/IPv6') || streamType == 'IPv6') return 'IPv6';
    if (streamType.endsWith('/IPv4') || streamType == 'IPv4') return 'IPv4';
    return null;
  }

  String get label {
    if (streamType == 'PeerRelay') return '设备中继 · 端到端加密';
    final protocol = switch (streamType.split('/').first) {
      'Nearlink' => 'nearLink',
      'IPv6' || 'IPv4' || 'Relay' => '',
      final other => other,
    };
    final mode = switch (direct) {
      true => '直连',
      false => protocol == 'WebRTC' ? 'TURN 中继' : '中继',
      null => '',
    };
    return [
      [family, if (mode.isNotEmpty) mode].whereType<String>().join(' '),
      protocol,
    ].where((part) => part.isNotEmpty).join(' · ');
  }
}

typedef LatencyComparison = ({int ipv4, int ipv6});

/// Use distinct quality reports. Video and delay events arrive separately.
class Ipv4Quality {
  final _delays = <int>[];
  int _highLoss = 0;
  int? _recentIpv6;
  LatencyComparison? comparison;

  // A poor IPv4 connection alone is only a reason to try IPv6 when no
  // comparable measurement exists. Never override evidence of a slower path.
  bool get suggestIpv6 =>
      comparison != null ||
      (_recentIpv6 == null &&
          (_highLoss >= 3 ||
              (_delays.length == 3 && _delays.every((ms) => ms > 150))));

  void update({String? delay, String? loss, String? recentIpv6}) {
    final ms = int.tryParse(delay ?? '');
    final percent = double.tryParse(loss ?? '');
    if (ms != null && ms >= 0) {
      if (_delays.length == 3) _delays.removeAt(0);
      _delays.add(ms);
    }
    if (percent != null && percent >= 0 && percent <= 100) {
      _highLoss = percent >= 5 ? _highLoss + 1 : 0;
    }
    if (recentIpv6 != null) _recentIpv6 = int.tryParse(recentIpv6);
    final ipv6 = _recentIpv6;
    comparison = null;
    if (ipv6 == null || ipv6 <= 0 || _delays.length < 3) return;
    final ipv4 = (_delays.toList()..sort())[1];
    if (ipv4 > 50 && ipv4 - ipv6 >= 15 && ipv6 * 5 <= ipv4 * 4) {
      comparison = (ipv4: ipv4, ipv6: ipv6);
    }
  }
}
