import 'dart:async';

/// Rust owns the durable rows and receipts. A single sender drains each peer
/// in journal order, even if startup, presence and the composer wake it together.
class ConversationOutbox {
  final Future<List<String>> Function(String peer) pending;
  final Future<void> Function(String peer, String id) deliver;
  final void Function(Object error) onError;
  final _running = <String>{};
  final _again = <String>{};
  final _retry = <String, Timer>{};
  final _failures = <String, int>{};
  final _needsVerification = <String>{};
  bool _closed = false;

  ConversationOutbox({required this.pending, required this.deliver, required this.onError});

  Future<void> wake(String peer, {bool verified = false}) async {
    if (verified) _needsVerification.remove(peer);
    if (_closed || _needsVerification.contains(peer)) return;
    _retry.remove(peer)?.cancel();
    if (!_running.add(peer)) {
      _again.add(peer);
      return;
    }
    try {
      do {
        _again.remove(peer);
        for (final id in await pending(peer)) {
          if (_closed) return;
          await deliver(peer, id);
        }
      } while (_again.contains(peer) && !_closed);
      _failures.remove(peer);
    } on ConversationVerificationRequired {
      _needsVerification.add(peer);
    } catch (error) {
      onError(error);
      if (!_closed) {
        final failures = ((_failures[peer] ?? 0) + 1).clamp(1, 6);
        _failures[peer] = failures;
        _retry[peer] = Timer(Duration(seconds: 5 << (failures - 1)), () => wake(peer));
      }
    } finally {
      _again.remove(peer);
      _running.remove(peer);
    }
  }

  void dispose() {
    _closed = true;
    for (final timer in _retry.values) {
      timer.cancel();
    }
    _retry.clear();
  }
}

class ConversationVerificationRequired implements Exception {}
