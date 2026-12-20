import 'package:flutter_hbb/models/session_reconnect.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const busy = {
    'type': 'error',
    'title': 'Connection Error',
    'text': 'Failed to connect via rendezvous server: Please try later',
  };
  test('only the native temporary rendezvous failure is retryable', () {
    bool retry(String text) =>
        isTransientDirectConnectionError('error', 'Connection Error', text);
    expect(retry(busy['text']!), isTrue);
    expect(retry('Failed to connect via rendezvous server'), isTrue);
    expect(retry('Failed to connect via rendezvous server: key mismatch'),
        isFalse);
    expect(retry('Remote desktop is offline'), isFalse);
    expect(retry('ID does not exist'), isFalse);
    expect(
        isTransientDirectConnectionError('error', 'Login Error', busy['text']!),
        isFalse);
  });

  testWidgets('folder sync gets one new negotiation before login',
      (tester) async {
    final retry = FolderSyncLoginRetry();
    var calls = 0;
    expect(retry.handle(busy, () => calls++), isTrue);
    await tester.pump(const Duration(seconds: 1));
    expect(calls, 1);
    expect(retry.handle(busy, () => calls++), isFalse);
  });

  testWidgets('login, approval and cancellation disarm a pending file retry',
      (tester) async {
    var calls = 0;
    for (final type in [
      null,
      'input-password',
      're-input-password',
      'input-2fa',
      'wait-remote-accept-nook'
    ]) {
      final retry = FolderSyncLoginRetry();
      expect(retry.handle(busy, () => calls++), isTrue);
      if (type == null) {
        retry.finish();
      } else {
        expect(retry.handle({'type': type}, () => calls++), isFalse);
      }
      expect(retry.handle(busy, () => calls++), isFalse);
    }
    await tester.pump(const Duration(seconds: 2));
    expect(calls, 0);
  });

  test('direct transport errors from either attempt allow a fresh rendezvous',
      () {
    const prefix =
        'No direct connection could be established; nearDesk does not use relays: ';
    bool canRetry(String reason, {String title = 'Connection Error'}) =>
        isTransientDirectConnectionError('error', title, prefix + reason);
    expect(canRetry('No direct transport available'), isTrue);
    expect(isTransientDirectConnectionError('error', 'Connection Error',
        'No direct connection could be established: No direct transport available'), isTrue);
    expect(canRetry('Failed to connect to 192.0.2.104:21520'), isTrue);
    expect(
        canRetry('no nearLink path to [192.0.2.1:21520] within 18s'), isTrue);
    expect(canRetry('UDP candidate search timed out: 0 received'), isTrue);
    const iceTimeout =
        'WebRTC failed: WebRTC wait_connected timeout; fallback failed: ';
    const mappedHandshakeTimeout = 'no direct path was found within the budget';
    expect(canRetry(mappedHandshakeTimeout), isTrue);
    expect(canRetry(iceTimeout + mappedHandshakeTimeout), isTrue);
    expect(canRetry('${iceTimeout}$mappedHandshakeTimeout: identity mismatch'),
        isFalse);
    expect(canRetry('${iceTimeout}UDP candidate search timed out: 0 received'),
        isTrue);
    expect(canRetry('${iceTimeout}peer identity mismatch'), isFalse);
    expect(canRetry('peer identity mismatch'), isFalse);
    expect(
        canRetry('Failed to connect to peer', title: 'Login Error'), isFalse);
    expect(
        isTransientDirectConnectionError(
            're-input-password', 'Wrong Password', ''),
        isFalse);
  });

  testWidgets(
      'a manual retry or successful connection cancels the pending retry',
      (tester) async {
    final retry = SessionReconnect();
    var calls = 0;
    retry.schedule(() => calls++);
    retry.cancel();
    await tester.pump(const Duration(seconds: 2));
    expect(calls, 0);
    retry.schedule(() => calls++);
    retry.schedule(() => calls++);
    await tester.pump(const Duration(seconds: 1));
    expect(calls, 1);
    expect(retry.delaySeconds, 2);
    retry.schedule(() => calls++);
    retry.reset();
    await tester.pump(const Duration(minutes: 1));
    expect(calls, 1);
    expect(retry.delaySeconds, 1);
  });

  testWidgets('repeated transport failures bound the wait between attempts',
      (tester) async {
    final retry = SessionReconnect();
    for (final seconds in [1, 2, 4, 8, 16, 30, 30]) {
      expect(retry.delaySeconds, seconds);
      var fired = false;
      retry.schedule(() => fired = true);
      await tester.pump(Duration(seconds: seconds));
      expect(fired, isTrue);
    }
  });
}
