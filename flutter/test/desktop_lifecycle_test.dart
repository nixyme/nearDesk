import 'dart:async';
import 'package:flutter_hbb/utils/desktop_lifecycle.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('last window stays hidden while the host is available', () async {
    final calls = <String>[];
    final lifecycle = DesktopLifecycle(
      hasWindows: () => false,
      keepResident: () async => true,
      hasBackgroundWork: () => false,
      closeChildren: () async => calls.add('children'),
      closeMain: () async => calls.add('main'),
    );
    await lifecycle.windowsChanged();
    expect(calls, isEmpty);
    await lifecycle.exit();
    expect(calls, ['children', 'main']);
  });

  testWidgets('portable host closes once pending transfers or sessions finish',
      (tester) async {
    var busy = true;
    var closed = 0;
    final lifecycle = DesktopLifecycle(
      hasWindows: () => false,
      keepResident: () async => false,
      hasBackgroundWork: () => busy,
      retryAfter: const Duration(seconds: 1),
      closeChildren: () async {},
      closeMain: () async => closed++,
    );
    await lifecycle.windowsChanged();
    await tester.pump(const Duration(seconds: 1));
    expect(closed, 0);
    busy = false;
    await tester.pump(const Duration(seconds: 1));
    expect(closed, 1);
  });

  test('reopening the main window during a slow residency check cancels close', () async {
    var visible = false;
    final resident = Completer<bool>();
    final waiting = Completer<void>();
    var closed = false;
    final lifecycle = DesktopLifecycle(
      hasWindows: () => visible,
      keepResident: () {
        waiting.complete();
        return resident.future;
      },
      hasBackgroundWork: () => false,
      closeChildren: () async => fail('window reopened'),
      closeMain: () async => closed = true,
    );
    final close = lifecycle.windowsChanged();
    await waiting.future;
    visible = true;
    resident.complete(false);
    await close;
    expect(closed, false);
  });

  test('tray exit overrides residency and waits for SSH shutdown exactly once', () async {
    final resident = Completer<bool>();
    final waiting = Completer<void>();
    final stoppingSsh = Completer<void>();
    final stopped = Completer<void>();
    final calls = <String>[];
    late final DesktopLifecycle lifecycle;
    lifecycle = DesktopLifecycle(
      hasWindows: () => false,
      keepResident: () {
        waiting.complete();
        return resident.future;
      },
      hasBackgroundWork: () => true,
      closeChildren: () async {
        calls.add('children');
        await lifecycle.windowsChanged();
        stoppingSsh.complete();
        await stopped.future;
      },
      closeMain: () async => calls.add('main'),
    );
    final auto = lifecycle.windowsChanged();
    await waiting.future;
    final exit = lifecycle.exit();
    final repeated = lifecycle.exit();
    // A blocked folder-store read must never hold an explicit exit.
    await stoppingSsh.future;
    expect(calls, ['children']);
    stopped.complete();
    await Future.wait([auto, exit, repeated]);
    expect(calls, ['children', 'main']);
  });

  test('a child shutdown failure leaves the main process available for retry', () async {
    var attempts = 0;
    var closed = false;
    final lifecycle = DesktopLifecycle(
      hasWindows: () => true,
      keepResident: () async => true,
      hasBackgroundWork: () => false,
      closeChildren: () async {
        if (++attempts == 1) throw StateError('SSH still open');
      },
      closeMain: () async => closed = true,
    );
    await expectLater(lifecycle.exit(), throwsStateError);
    expect(closed, false);
    await lifecycle.exit();
    expect(closed, true);
  });
}
