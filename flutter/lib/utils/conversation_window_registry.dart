/// Coalesces rapid opens and forgets native windows that have been closed.
class ConversationWindowRegistry {
  final Future<int> Function(String) create;
  final Future<bool> Function(int) exists;
  final Future<void> Function(int) focus;
  final _windows = <String, int>{};
  final _opening = <String, Future<int>>{};
  ConversationWindowRegistry(
      {required this.create, required this.exists, required this.focus});
  int? windowFor(String peer) => _windows[peer];
  List<int> get ids => _windows.values.toList();

  Future<int> open(String peer) {
    final pending = _opening[peer];
    if (pending != null) return pending;
    final future = _open(peer);
    _opening[peer] = future;
    return future.whenComplete(() => _opening.remove(peer));
  }

  Future<int> _open(String peer) async {
    final previous = _windows[peer];
    if (previous != null && await exists(previous)) {
      await focus(previous);
      return previous;
    }
    _windows.remove(peer);
    final id = await create(peer);
    _windows[peer] = id;
    return id;
  }

  void forget(List<int> closed) =>
      _windows.removeWhere((_, id) => closed.contains(id));
}
