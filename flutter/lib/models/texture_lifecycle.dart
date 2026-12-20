import 'dart:async';

/// Owns a native texture even when creation finishes after its view closes.
class TextureLifecycle {
  final Future<int?> Function() allocate;
  final Future<int?> Function(int) output;
  final void Function(int, int) attach;
  final void Function() detach;
  final Future<void> Function(int) release;
  final void Function(Object) onFailure;
  final void Function(Object) onCleanupError;
  final Duration releaseDelay;

  Future<void>? _creation;
  Future<void>? _disposal;
  Future<void>? _release;
  int? _id;
  bool _disposed = false;
  bool _attached = false;

  TextureLifecycle({
    required this.allocate,
    required this.output,
    required this.attach,
    required this.detach,
    required this.release,
    required this.onFailure,
    required this.onCleanupError,
    this.releaseDelay = const Duration(milliseconds: 100),
  });

  Future<void> create() => _creation ??= _create();

  Future<void> _create() async {
    if (_disposed) return;
    try {
      final id = await allocate();
      if (id == null || id < 0) {
        throw StateError('Native texture creation failed');
      }
      _id = id;
      if (_disposed) return;
      final ptr = await output(id);
      if (_disposed) return;
      // Windows getTexturePtr returns -1 if the texture key is missing.
      if (ptr == null || ptr <= 0) {
        throw StateError('Native texture has no output');
      }
      // Registration may fail after the native side has stored this pointer.
      _attached = true;
      attach(id, ptr);
    } catch (error) {
      if (!_disposed) onFailure(error);
      if (_attached) {
        try {
          detach();
          _attached = false;
          await Future<void>.delayed(releaseDelay);
        } catch (cleanupError) {
          // Keep the allocation alive if the renderer may still reference it.
          onCleanupError(cleanupError);
        }
      }
    } finally {
      if (!_attached) await _releaseOnce();
    }
  }

  Future<void> dispose({bool unregister = true}) {
    if (_disposal != null) return _disposal!;
    _disposed = true;
    final wasAttached = _attached;
    // Detach before the first await so a replacement cannot be unregistered
    // by this old owner after it has installed its own output.
    if (_attached && unregister) {
      try {
        detach();
      } catch (error) {
        onCleanupError(error);
        return _disposal = Future<void>.value();
      }
    }
    return _disposal = _dispose(wasAttached);
  }

  Future<void> _dispose(bool wasAttached) async {
    await _creation;
    if (wasAttached) await Future<void>.delayed(releaseDelay);
    await _releaseOnce();
  }

  Future<void> _releaseOnce() => _release ??= _releaseNative();

  Future<void> _releaseNative() async {
    final id = _id;
    if (id == null) return;
    _id = null;
    try {
      await release(id);
    } catch (error) {
      onCleanupError(error);
    }
  }
}
