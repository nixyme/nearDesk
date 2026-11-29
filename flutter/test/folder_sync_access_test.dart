import 'package:flutter_hbb/models/folder_sync_access.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  final receipts = <String, String>{};
  final revisions = <String, String>{};
  final missing = <String>{};
  FolderSyncAccess engine() => FolderSyncAccess(
      revision: (peer) => revisions[peer] ?? '',
      available: (peer) => !missing.contains(peer),
      read: (peer) => receipts[peer] ?? '',
      write: (peer, value, expected) {
        final current = receipts[peer] ?? '';
        if (expected != null && current != expected) return current;
        return receipts[peer] = value;
      });

  setUp(() {
    receipts.clear();
    revisions.clear();
    missing.clear();
  });

  test('missing credentials block even the first silent login', () async {
    final access = engine();
    missing.add('laptop');
    await expectLater(access.begin('laptop'), throwsStateError);
    expect(access.reasonFor('laptop'), contains('保存'));
    access.verified('laptop');
    expect(receipts, isEmpty);
    missing.clear();
    (await access.begin('laptop')).finish();
    expect(access.reasonFor('laptop'), isNull);
  });

  test('data and definition jobs share a hold across restart and until a real change', () async {
    final access = engine();
    final first = await access.begin('office');
    final alsoWaiting = expectLater(access.begin('office'), throwsStateError);
    final reason = first.challenge('re-input-password');
    expect(reason, contains('已保存的密码'));
    await alsoWaiting;
    expect(access.reasonFor('office'), reason);

    final restarted = engine();
    restarted.refresh('office');
    expect(restarted.reasonFor('office'), reason);
    await expectLater(restarted.begin('office'), throwsStateError);
    (await restarted.begin('home')).finish();
    revisions['office'] = 'new-choice';
    (await restarted.begin('office')).finish();
    expect(restarted.reasonFor('office'), isNull);
  });

  test('cross-window successful verification allows the same password after 2FA', () async {
    final access = engine();
    final foreground = engine();
    final first = await access.begin('home');
    expect(first.challenge('input-2fa'), contains('两步验证'));
    await expectLater(access.begin('home'), throwsStateError);
    foreground.verified('home');
    access.refresh('home');
    expect(access.reasonFor('home'), isNull);
    (await access.begin('home')).finish();

    final late = await access.begin('home');
    foreground.verified('home');
    late.challenge('re-input-password');
    (await access.begin('home')).finish();
  });

  test('session choice arriving after native peer info holds future jobs', () async {
    final access = engine();
    final session = await access.begin('home');
    session.authenticated();
    final concurrent = await access.begin('home');
    expect(session.challenge('select-windows-session'), contains('Windows'));
    concurrent.finish();
    await expectLater(access.begin('home'), throwsStateError);
  });

  test('explicit file permission denial holds only that peer', () async {
    final access = engine();
    final denied = await access.begin('home');
    expect(denied.challenge('error', title: 'Login Error', text: 'No permission of file transfer'),
        contains('需要授权'));
    await expectLater(access.begin('home'), throwsStateError);
    (await access.begin('office')).finish();
  });

  test('network failures can retry and a stale credential failure cannot block its replacement', () async {
    final access = engine();
    final first = await access.begin('laptop');
    expect(first.challenge('error'), isNull);
    first.finish();
    final second = await access.begin('laptop');
    revisions['laptop'] = 'updated';
    second.challenge('re-input-password');
    final current = await access.begin('laptop');
    expect(current.challenge('wait-remote-accept-nook'), contains('需要授权'));
    await expectLater(access.begin('laptop'), throwsStateError);
  });
}
