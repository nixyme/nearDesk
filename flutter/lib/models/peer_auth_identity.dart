import 'package:flutter/foundation.dart' show kIsWeb;
import 'package:flutter_hbb/common.dart' show translate;
import 'platform_model.dart';

/// Resolves the requested peer in this engine, even when no contacts UI is open.
/// Names are display metadata. Authentication continues to use the session ID.
String peerAuthLabel(String peerId, {String hostname = ''}) {
  // Custom-server connection strings can contain private settings after '?'.
  final id = peerId.split('?').first.trim();
  String? name(String value) {
    final trimmed = value.trim();
    final isId = trimmed.toLowerCase() == id.toLowerCase() ||
        (RegExp(r'^\d+$').hasMatch(id) && trimmed.replaceAll(' ', '') == id);
    if (trimmed.isEmpty || isId || trimmed.runes.length > 255 ||
        _unsafeDisplay.hasMatch(trimmed)) return null;
    return trimmed;
  }

  final explicit = name(hostname);
  if (explicit != null) return explicit;
  if (!kIsWeb && id.isNotEmpty) {
    final saved = name(bind.mainGetCommonSync(key: 'peer-auth-name:$id'));
    if (saved != null) return saved;
  }
  final unknown = translate('Unknown hostname');
  return id.isEmpty || _unsafeDisplay.hasMatch(id) ? unknown : '$unknown (ID $id)';
}

final _unsafeDisplay = RegExp(r'[\x00-\x1f\x7f-\x9f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]');
