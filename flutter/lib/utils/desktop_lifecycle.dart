import 'dart:async';

/// The main process owns all desktop windows. Coalesce simultaneous close events
/// so an explicit tray exit can finish an in-progress last-window close.
class DesktopLifecycle {
  final bool Function() hasWindows;
  final Future<bool> Function() keepResident;
  final bool Function() hasBackgroundWork;
  final Duration retryAfter;
  final Future<void> Function() closeChildren;
  final Future<void> Function() closeMain;

  DesktopLifecycle({
    required this.hasWindows,
    required this.keepResident,
    required this.hasBackgroundWork,
    this.retryAfter = const Duration(seconds: 5),
    required this.closeChildren,
    required this.closeMain,
  });

  Future<void>? _closing;
  bool _explicit = false;
  Timer? _retry;
  Completer<bool>? _skipResidency;

  bool _temporarilyBusy() {
    if (!hasBackgroundWork()) return false;
    _retry ??= Timer(retryAfter, () {
      _retry = null;
      unawaited(windowsChanged());
    });
    return true;
  }

  Future<void> windowsChanged() async {
    // Child windows notify the main engine during closeChildren. Waiting on our
    // own close here would deadlock the child-window method call.
    if (_closing != null || hasWindows()) return;
    await _start();
  }

  Future<void> exit() {
    _retry?.cancel();
    _retry = null;
    _explicit = true;
    final skip = _skipResidency;
    if (skip != null && !skip.isCompleted) skip.complete(false);
    return _closing ?? _start();
  }

  Future<void> _start() {
    // Set _closing before invoking any callback, including synchronous ones.
    return _closing = Future.microtask(() async {
      try {
        if (!_explicit) {
          final skip = _skipResidency = Completer<bool>();
          final resident = await Future.any([keepResident(), skip.future]);
          if (!_explicit && (resident || hasWindows() || _temporarilyBusy())) return;
        }
        await closeChildren();
        if (_explicit || (!hasWindows() && !_temporarilyBusy())) await closeMain();
      } finally {
        _skipResidency = null;
        _explicit = false;
        _closing = null;
      }
    });
  }
}
