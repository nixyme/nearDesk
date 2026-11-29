import 'dart:async';

import 'package:flutter_hbb/common.dart' show SessionID;
import 'package:flutter_hbb/models/contact_release.dart';
import 'package:flutter_hbb/models/folder_sync_model.dart';
import 'package:flutter_test/flutter_test.dart';

class CheckRun extends FolderSyncRun {
  final done = Completer<Map<String, dynamic>>();
  bool cancelled = false;
  @override
  Future<Map<String, dynamic>> get result => done.future;
  @override
  void cancel() {
    cancelled = true;
    if (!done.isCompleted) done.complete({'state': 'disabled'});
  }
}

void main() {
  test('only the product release hint is read from peer info', () {
    expect(contactReleaseVersion('{"neardesk-release-version":"1.5.129"}'), '1.5.129');
    for (final data in [null, '', '{', '[]', '{"version":"1.5.129"}',
      '{"neardesk-release-version":129}']) {
      expect(contactReleaseVersion(data), isEmpty);
    }
  });

  test('same and older clients without support cost no exchange; either version difference uses the authenticated session', () async {
    final session = SessionID('00000000-0000-4000-8000-000000000001');
    final sessions = <SessionID>[];
    var enabled = true;
    final checks = ContactReleaseChecks(enabled: () => enabled,
        localVersion: () async => '1.5.128',
        exchange: (id) async { sessions.add(id); return '{"state":"offered"}'; });
    expect((await checks.check('home', '', session))['state'], 'incompatible');
    expect((await checks.check('home', '1.5.128', session))['state'], 'current');
    expect(sessions, isEmpty);
    expect((await checks.check('home', '1.5.129', session))['state'], 'offered');
    expect((await checks.check('home', '1.5.129', session))['state'], 'recent');
    expect((await checks.check('office', '1.5.127', session))['state'], 'offered');
    expect(sessions, [session, session]);
    enabled = false;
    expect((await checks.check('office', '1.5.130', session))['state'], 'disabled');
    expect(sessions, hasLength(2));
  });

  test('contacts without shared folders are checked one at a time, and recent active sessions are reused', () async {
    var stamp = DateTime(2026);
    final peers = <String>[];
    final runs = <CheckRun>[];
    var enabled = true;
    final schedule = ContactReleaseScheduler(enabled: () => enabled,
        recent: (peer) => peer == 'syncing', now: () => stamp, open: (peer) {
          peers.add(peer);
          final run = CheckRun();
          runs.add(run);
          return run;
        });
    addTearDown(schedule.dispose);
    final contacts = <String,bool?>{'syncing':true,'office':false,'home':true,'laptop':null};
    schedule.refresh(contacts);
    expect(peers, ['home']);
    schedule.refresh(contacts);
    expect(peers, ['home']);
    runs[0].done.complete({'state':'current'});
    await Future<void>.delayed(Duration.zero);
    schedule.refresh(contacts);
    expect(peers, hasLength(1));
    stamp = stamp.add(const Duration(seconds: 10));
    contacts['office'] = true;
    schedule.refresh(contacts);
    expect(peers, ['home','office']);
    enabled = false;
    schedule.refresh(contacts);
    expect(runs[1].cancelled, isTrue);
    await Future<void>.delayed(Duration.zero);
    stamp = stamp.add(const Duration(minutes: 3));
    schedule.refresh(contacts);
    expect(peers, hasLength(2));
  });

  test('failed logins back off and regaining presence after offline can retry', () async {
    var stamp = DateTime(2026);
    final attempts = <CheckRun>[];
    final schedule = ContactReleaseScheduler(enabled: () => true, recent: (_) => false,
        now: () => stamp, open: (_) {
          final r = CheckRun();
          attempts.add(r);
          return r;
        });
    addTearDown(schedule.dispose);
    schedule.refresh({'peer': true});
    attempts.single.done.completeError(StateError('credential refused'));
    await Future<void>.delayed(Duration.zero);
    stamp = stamp.add(const Duration(seconds: 20));
    schedule.refresh({'peer': true});
    expect(attempts, hasLength(1));
    schedule.refresh({'peer': false});
    schedule.refresh({'peer': true});
    expect(attempts, hasLength(2));
  });
}
