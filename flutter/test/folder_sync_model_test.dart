import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/models/folder_sync_model.dart';
import 'package:flutter_hbb/models/agent_workspace.dart';
import 'package:flutter_hbb/models/sync_watch_filter.dart';

class Run extends FolderSyncRun {
  final done = Completer<Map<String, dynamic>>();
  bool cancelled = false;
  @override
  Future<Map<String, dynamic>> get result => done.future;
  @override
  void cancel() {
    cancelled = true;
  }
}

SyncFolder folder(
        {String id = 'team',
        String owner = 'other',
        bool paused = false,
        bool deleted = false,
        List<SyncTarget>? participants,
        String? local}) =>
    SyncFolder(
        id: id,
        name: '团队资料',
        owner: owner,
        revision: 1,
        mode: 'both',
        interval: 30,
        paused: paused,
        deleted: deleted,
        participants: participants ??
            [
              SyncTarget(peer: 'other', root: r'C:\Other\Team'),
              SyncTarget(peer: 'me', root: local ?? Directory.systemTemp.path),
              const SyncTarget(peer: 'third', root: r'D:\Third\Team'),
            ]);

FolderSyncModel model(
        {required Future<String> Function() read,
        Future<void> Function(String)? write,
        FolderSyncRun Function(FolderPair)? execute,
        FolderSyncRun Function(FolderPair)? localExecute,
        String localPeer = 'me',
        bool Function()? updatePending,
        DateTime Function()? now,
        Stream<FileSystemEvent> Function(String root)? watch,
        Duration debounce = const Duration(milliseconds: 800)}) =>
    FolderSyncModel(
        read: read,
        write: (raw, _, __) async => await write?.call(raw),
        execute: execute ?? (_) => Run(),
        localExecute: localExecute,
        localId: () => localPeer,
        updatePending: updatePending,
        now: now,
        watch: watch,
        debounce: debounce);

void main() {
  test('agent observes the actual scheduler and cannot start a paused or changed folder', () async {
    final paused = folder(paused: true);
    final instance = model(read: () async => jsonEncode([paused.toJson()]));
    addTearDown(instance.dispose);
    await instance.load(schedule: false);
    final snapshot = agentSyncResult(instance, {'action':'sync_status', 'folder_id':'team'});
    expect(snapshot['paused'], true);
    expect(snapshot['scheduled'], false);
    expect(snapshot['last_completed_ms'], isNull);
    expect(() => agentSyncResult(instance, {'action':'sync_now', 'folder_id':'team', 'revision':1}),
        throwsStateError);
    expect(() => agentSyncResult(instance, {'action':'sync_now', 'folder_id':'other', 'revision':1}),
        throwsStateError);
  });
  test('worker drains its current round before the foreground can take over', () async {
    final record = jsonEncode([folder().toJson()]);
    var owner = false, released = false;
    final runs = <Run>[];
    final model = FolderSyncModel(
      read: () async => record, write: (_, __, ___) async {}, localId: () => 'me',
      claimScheduler: (_) => owner, releaseScheduler: () => released = true,
      execute: (_) { final run = Run(); runs.add(run); return run; },
    );
    await model.load(schedule: false);
    model.syncNow('team');
    expect(runs, isEmpty);
    owner = true;
    model.tick();
    await Future<void>.delayed(Duration.zero);
    expect(runs, hasLength(1));
    owner = false;
    model.syncNow('team');
    model.dispose();
    expect(released, isFalse);
    runs.single.done.complete({});
    await Future<void>.delayed(Duration.zero);
    expect(released, isTrue);
    expect(runs, hasLength(1));
  });

  test('only the reported staging rename is absorbed by its own sync round', () {
    final receipts = SyncWatchLandings();
    final root = Directory.systemTemp.path;
    const temp = '.sync-partial-a0123456789abcdef0123456789abcde';
    final published = FileSystemMoveEvent('$root/$temp', false, '$root/doc.txt');
    expect(receipts.defer(published), isTrue);
    expect(receipts.needsFollowUp, isTrue);
    receipts.confirm(root, temp, 'other.txt');
    expect(receipts.needsFollowUp, isTrue);
    receipts.confirm(root, temp, 'doc.txt');
    expect(receipts.needsFollowUp, isFalse);
    expect(receipts.defer(FileSystemModifyEvent('$root/doc.txt', false, true)), isFalse);
  });
  test('watch filtering preserves moves into scope and ignore-file edits', () async {
    final dir = await Directory.systemTemp.createTemp('sync-watch-');
    addTearDown(() => dir.delete(recursive: true));
    final rules = File('${dir.path}/.sync-ignore');
    await rules.writeAsString('*.tmp\nbuild\n');
    final filter = SyncWatchFilter(dir.path);
    await filter.reload();
    FileSystemCreateEvent created(String name) =>
        FileSystemCreateEvent('${dir.path}/$name', false);
    expect(filter.ignoreEvent(created('build/doc.txt')), isTrue);
    expect(filter.ignoreEvent(created('docs/a.tmp')), isTrue);
    expect(filter.ignoreEvent(created('.neardesk-history/archive/a')), isTrue);
    expect(filter.ignoreEvent(created('a.sync-partial-123')), isTrue);
    expect(filter.ignoreEvent(created('docs/a.txt')), isFalse);
    expect(filter.rulesChanged(created('.sync-ignore')), isTrue);
    expect(filter.ignoreEvent(FileSystemMoveEvent('${dir.path}/a.tmp', false,
        '${dir.path}/kept.txt')), isFalse);
    await rules.writeAsString('');
    await filter.reload();
    expect(filter.ignoreEvent(created('docs/a.tmp')), isFalse);
  });
  test('queued host update retires data and definition sessions and resumes without editing the folder', () async {
    var pending = false;
    final shared = folder(owner: 'me');
    final raw = jsonEncode([shared.toJson()]);
    final runs = <Run>[];
    final requests = <FolderPair>[];
    final events = StreamController<FileSystemEvent>.broadcast();
    final m = model(
        read: () async => raw,
        write: (_) async => fail('maintenance must not overwrite shared folder settings'),
        updatePending: () => pending,
        watch: (_) => events.stream,
        debounce: Duration.zero,
        execute: (pair) {
          requests.add(pair);
          final run = Run();
          runs.add(run);
          return run;
        });
    addTearDown(m.dispose);
    addTearDown(events.close);
    await m.load(schedule: false);
    m.tick();
    m.tick();
    expect(requests.map((p) => p.request['operation']), [null, 'define']);
    pending = true;
    m.tick();
    expect(runs.every((run) => run.cancelled), isTrue);
    runs[0].done.completeError(StateError('file connection closed'));
    runs[1].done.complete({'defined': true});
    events.add(FileSystemCreateEvent('new-file', false));
    await Future<void>.delayed(const Duration(milliseconds: 10));
    m.tick();
    expect(requests, hasLength(2));
    expect(m.pendingDefinitions(shared.id), 2);
    final request = <String, dynamic>{'action': 'sync_status', 'folder_id': shared.id};
    expect(agentSyncResult(m, request)['waiting_for_update'], isTrue);
    expect(agentSyncResult(m, request)['pending_definitions'], 2);
    expect(m.folderStatus(shared.id).failed, isFalse);
    expect(m.folderStatus(shared.id).message, contains('更新'));
    expect(m.folders.single.revision, shared.revision);
    expect(m.folders.single.paused, isFalse);
    pending = false;
    m.tick();
    m.tick();
    expect(agentSyncResult(m, request)['waiting_for_update'], isFalse);
    expect(requests.skip(2).map((p) => p.request['operation']), [null, 'define']);
  });

  test('an unacknowledged folder shows the delivery error until the peer confirms it', () async {
    var clock = DateTime(2026);
    var received = false;
    final record = folder(owner: 'me', paused: true);
    final m = model(
        read: () async => jsonEncode([record.toJson()]),
        now: () => clock,
        execute: (pair) => Run()..done.complete(pair.peer == 'other' && !received
            ? {'error': 'remote parent missing'}
            : {'defined': true}));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    final target = m.targetStatus(record.id, 'other');
    expect(target.definitionError, 'remote parent missing');
    received = true;
    clock = clock.add(const Duration(minutes: 1));
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(target.definitionError, isNull);
  });

  test('queue arriving between two participants defers the next one before another timer tick', () async {
    var pending = false;
    final runs = <Run>[];
    final m = model(
        read: () async => jsonEncode([folder().toJson()]),
        updatePending: () => pending,
        execute: (_) {
          final run = Run();
          runs.add(run);
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    pending = true;
    runs.single.done.complete({});
    await Future<void>.delayed(Duration.zero);
    expect(runs, hasLength(1));
    expect(m.folderStatus('team').busy, isFalse);
    expect(m.folderStatus('team').message, contains('更新'));
    pending = false;
    m.tick();
    expect(runs, hasLength(2));
  });

  test('one-way sync keeps the owner direction on all three computers',
      () async {
    for (final mode in ['send', 'receive']) {
      final shared = folder().copyWith(mode: mode);
      final record = jsonEncode([shared.toJson()]);
      for (final local in shared.participants) {
        final pairs = <FolderPair>[];
        final m = model(
            read: () async => record,
            localPeer: local.peer,
            execute: (pair) {
              pairs.add(pair);
              return Run()..done.complete({});
            });
        addTearDown(m.dispose);
        await m.load(schedule: false);
        m.tick();
        await Future<void>.delayed(Duration.zero);
        final isOwner = local.peer == shared.owner;
        final expected = isOwner ? mode : (mode == 'send' ? 'receive' : 'send');
        expect(pairs.map((p) => p.peer),
            isOwner ? ['me', 'third'] : [shared.owner]);
        expect(pairs.map((p) => p.request['mode']), everyElement(expected));
      }
    }
  });

  test('a round visits every other participant in order and merges the report',
      () async {
    final runs = <Run>[];
    final requests = <Map<String, dynamic>>[];
    final m = model(
        read: () async => jsonEncode([folder().toJson()]),
        execute: (pair) {
          requests.add(pair.request);
          final run = Run();
          runs.add(run);
          return run;
        },
        now: () => DateTime(2026));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    expect(runs, hasLength(1));
    expect(requests.single['folder_id'], 'team');
    expect(requests.single['remote_root'], r'C:\Other\Team');
    expect(requests.single['operation'], isNull);
    runs.single.done.complete({'sent': 2, 'received': 1});
    await Future<void>.delayed(Duration.zero);
    expect(runs, hasLength(2));
    expect(requests.last['remote_root'], r'D:\Third\Team');
    runs.last.done.complete({'sent': 1, 'received': 1, 'deleted': 1});
    await Future<void>.delayed(Duration.zero);
    final state = m.folderStatus('team');
    expect(state.busy, isFalse);
    expect(state.failed, isFalse);
    expect(state.completed, isNull);
    expect(state.next, DateTime(2026).add(const Duration(seconds: 5)));
    expect(state.message, contains('自动核对其余电脑'));
    expect(state.message, contains('发送 3'));
    expect(state.message, contains('接收 2'));
    expect(state.message, contains('删除 1'));
    expect(m.targetStatus('team', 'other').message, contains('同步已完成'));
    expect(m.targetStatus('team', 'third').message, contains('同步已完成'));
  });

  test('one unreachable participant does not stop the others', () async {
    final runs = <Run>[];
    final m = model(
        read: () async => jsonEncode([
              folder(participants: const [
                SyncTarget(peer: 'offline', root: r'C:\Offline'),
                SyncTarget(peer: 'me', root: r'C:\Me'),
                SyncTarget(peer: 'online', root: r'C:\Online'),
              ]).toJson()
            ]),
        execute: (_) {
          final run = Run();
          runs.add(run);
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    runs.single.done.complete({'error': 'connection timed out'});
    await Future<void>.delayed(Duration.zero);
    expect(runs, hasLength(2));
    runs.last.done.complete({'sent': 1});
    await Future<void>.delayed(Duration.zero);
    final state = m.folderStatus('team');
    expect(state.failed, isTrue);
    expect(state.message, '1 台已同步 · 1 台待重试');
    expect(m.targetStatus('team', 'offline').failed, isTrue);
    expect(m.targetStatus('team', 'offline').message, contains('本轮未完成'));
    expect(m.targetStatus('team', 'online').failed, isFalse);
    expect(m.targetStatus('team', 'online').message, contains('同步已完成'));
  });

  test('a skipped pair is not a failure and does not claim work', () async {
    final runs = <Run>[];
    final m = model(
        read: () async => jsonEncode([folder().toJson()]),
        execute: (_) {
          final run = Run();
          runs.add(run);
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    runs.single.done.complete({'skipped': true});
    await Future<void>.delayed(Duration.zero);
    runs.last.done.complete({'skipped': true});
    await Future<void>.delayed(Duration.zero);
    final state = m.folderStatus('team');
    expect(state.failed, isFalse);
    expect(state.message, contains('另一台电脑正在同步'));
    expect(m.targetStatus('team', 'other').failed, isFalse);
    expect(m.targetStatus('team', 'other').message, contains('跳过'));
  });

  test('pausing cancels the round and a late result cannot overwrite it',
      () async {
    final run = Run();
    final m = model(
        read: () async => jsonEncode([folder(owner: 'me').toJson()]),
        execute: (pair) => pair.definition != null
            ? (Run()..done.complete({'defined': true}))
            : run);
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(run.done.isCompleted, isFalse);
    await m.save(folder(owner: 'me', paused: true));
    expect(run.cancelled, isTrue);
    run.done.complete({'sent': 99});
    await Future<void>.delayed(Duration.zero);
    expect(m.folderStatus('team').busy, isFalse);
    expect(m.folderStatus('team').message, '已暂停');
    expect(m.targetStatus('team', 'other').message, '已暂停');
    expect(m.folderStatus('team').message, isNot(contains('99')));
  });

  test('a replacement waits for the cancelled worker to release its folder',
      () async {
    final runs = <Run>[];
    final m = model(
        read: () async => jsonEncode([folder().toJson()]),
        execute: (_) {
          final run = Run();
          runs.add(run);
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    m.tick();
    // A scheduler tick must not replace a round already in progress.
    expect(runs, hasLength(1));
    runs.single.done.complete({'sent': 1});
    await Future<void>.delayed(Duration.zero);
    expect(runs.length, greaterThanOrEqualTo(2));
    runs.last.done.complete({});
    await Future<void>.delayed(Duration.zero);
    expect(m.folderStatus('team').busy, isFalse);
  });

  testWidgets('a bulk change completes on the next automatic scan', (tester) async {
    final requests = <Map<String, dynamic>>[];
    final m = model(
        read: () async => jsonEncode([
              folder(participants: const [
                SyncTarget(peer: 'other', root: r'C:\Other'),
                SyncTarget(peer: 'me', root: r'C:\Me'),
              ]).toJson()
            ]),
        now: tester.binding.clock.now,
        execute: (pair) {
          requests.add(pair.request);
          return Run()..done.complete(requests.length == 1
              ? {'held': 15, 'sample': ['docs/a'], 'recheck': true}
              : {'deleted': 15});
        });
    try {
      await m.load();
      await tester.pump();
      expect(requests, hasLength(1));
      expect(m.folderStatus('team').completed, isNull);
      expect(m.targetStatus('team', 'other').message, contains('后台会自动复查'));
      final request = {'action': 'sync_status', 'folder_id': 'team'};
      expect(agentSyncResult(m, request)['held'], 15);
      await tester.pump(const Duration(seconds: 5));
      expect(requests, hasLength(2));
      expect(requests.map((r) => r['operation']), everyElement(isNull));
      expect(m.folderStatus('team').deleted, 15);
      expect(agentSyncResult(m, request)['held'], 0);
      expect(m.targetStatus('team', 'other').completed, isNotNull);
    } finally {
      m.dispose();
    }
  });

  test('folder records need participants, distinct peers and absolute roots',
      () async {
    final m = model(read: () async => '', execute: (_) => throw StateError('must not run'));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await expectLater(
        m.save(folder(owner: 'me', participants: const [])),
        throwsFormatException);
    await expectLater(
        m.save(folder(owner: 'me', participants: const [
          SyncTarget(peer: 'same', root: r'C:\Field'),
          SyncTarget(peer: 'me', root: r'C:\Me'),
          SyncTarget(peer: 'same', root: r'D:\Other'),
        ])),
        throwsFormatException);
    await expectLater(
        m.save(folder(owner: 'me', participants: const [
          SyncTarget(peer: 'me', root: r'C:\Me'),
          SyncTarget(peer: 'one', root: 'relative/path'),
        ])),
        throwsFormatException);
    await expectLater(
        m.save(folder(owner: 'other')), throwsFormatException,
        reason: 'only the owner may edit a record');
  });

  test('records and their participant directories survive reload', () async {
    var persisted = '';
    final m = model(
        read: () async => persisted,
        write: (value) async => persisted = value);
    await m.load(schedule: false);
    await m.save(folder(
        owner: 'me',
        participants: const [
          SyncTarget(peer: 'me', root: r'C:\Me\Team'),
          SyncTarget(peer: 'one', root: r'C:\One\Team'),
          SyncTarget(peer: 'two', root: '/home/me/team'),
        ]));
    m.dispose();
    final restored = model(read: () async => persisted);
    await restored.load(schedule: false);
    expect(restored.folders.single.owner, 'me');
    expect(restored.folders.single.participants.map((target) => target.peer),
        ['me', 'one', 'two']);
    expect(restored.folders.single.participants.last.root, '/home/me/team');
    restored.dispose();
  });

  test('the owner distributes the record to every participant', () async {
    final runs = <Run>[];
    final requests = <Map<String, dynamic>>[];
    final m = model(
        read: () async =>
            jsonEncode([folder(owner: 'me', paused: true).toJson()]),
        execute: (pair) {
          requests.add(pair.request);
          final run = Run();
          runs.add(run);
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    expect(runs, hasLength(1));
    expect(requests.single['operation'], 'define');
    expect(requests.single['definition'], isNotEmpty);
    runs.single.done.complete({'defined': true});
    await Future<void>.delayed(Duration.zero);
    m.tick();
    expect(runs, hasLength(2));
    runs.last.done.complete({'defined': true});
    await Future<void>.delayed(Duration.zero);
    expect(m.pendingDefinitions('team'), 0);
  });

  testWidgets('recurring rechecks still register the folder on every replica',
      (tester) async {
    final shared = folder(owner: 'me');
    final defined = <String>[];
    final m = model(
        read: () async => jsonEncode([shared.toJson()]),
        now: tester.binding.clock.now,
        execute: (pair) {
          if (pair.definition != null) {
            defined.add(pair.peer);
            return Run()..done.complete({'defined': true});
          }
          return Run()..done.complete({'held': 15, 'recheck': true});
        });
    try {
      await m.load();
      await tester.pump();
      await tester.pump(const Duration(seconds: 5));
      await tester.pump(const Duration(seconds: 5));
      expect(defined, ['other', 'third']);
      expect(m.pendingDefinitions(shared.id), 0);
      expect(m.folderStatus(shared.id).completed, isNull);
    } finally {
      m.dispose();
    }
  });

  testWidgets('startup retries disk and device ID, then resumes the same configuration',
      (tester) async {
    final valid = jsonEncode([folder(owner: 'me', paused: true).toJson()]);
    var raw = '{"error":"disk read failed"}';
    var id = '';
    final peers = <String>[];
    final m = FolderSyncModel(
        read: () async => raw,
        write: (_, __, ___) async {},
        localId: () => id,
        execute: (pair) {
          peers.add(pair.peer);
          return Run()..done.complete({'defined': true});
        });
    try {
      await m.load();
      expect(m.loaded, isFalse);
      expect(m.error, contains('disk read failed'));
      raw = valid;
      await tester.pump(const Duration(seconds: 5));
      expect(m.loaded, isFalse);
      expect(peers, isEmpty);
      id = 'me';
      await tester.pump(const Duration(seconds: 5));
      expect(m.loaded, isTrue);
      expect(m.error, isNull);
      expect(m.folders, hasLength(1));
      expect(peers, isNotEmpty);
      await m.load();
      expect(m.folders, hasLength(1));
      raw = '{bad';
      await tester.pump(const Duration(seconds: 5));
      expect(m.error, isNotNull);
      expect(m.folders, hasLength(1));
      raw = valid;
      await tester.pump(const Duration(seconds: 5));
      expect(m.error, isNull);
    } finally {
      m.dispose();
    }
  });

  test('removing a participant pushes the updated record to the removed host',
      () async {
    const me = SyncTarget(peer: 'me', root: r'C:\Me');
    const a = SyncTarget(peer: 'a', root: r'C:\A');
    const b = SyncTarget(peer: 'b', root: r'C:\B');
    var persisted = jsonEncode([
      folder(owner: 'me', participants: const [me, a, b]).toJson()
    ]);
    final peers = <String>[];
    final definitions = <String>[];
    final runs = <Run>[];
    final m = model(
        read: () async => persisted,
        write: (value) async => persisted = value,
        execute: (pair) {
          peers.add(pair.peer);
          definitions.add(pair.definition!);
          final run = Run();
          runs.add(run);
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await m.save(folder(owner: 'me', paused: true, participants: const [me, a]));
    expect(m.pendingDefinitions('team'), 2);
    runs.first.done.complete({'defined': true});
    await Future<void>.delayed(Duration.zero);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(peers, containsAll(['a', 'b']));
    final removedRecord =
        jsonDecode(definitions[peers.indexOf('b')]) as Map;
    expect(
        (removedRecord['participants'] as List)
            .any((target) => target['peer'] == 'b'),
        isFalse);
    runs.last.done.complete({'defined': true});
    await Future<void>.delayed(Duration.zero);
  });

  test('an offline removed computer receives its stop after edits and restart',
      () async {
    const me = SyncTarget(peer: 'me', root: '/me');
    const a = SyncTarget(peer: 'a', root: '/a');
    const b = SyncTarget(peer: 'b', root: '/former');
    final first = folder(owner: 'me', paused: true, participants: [me, a, b]);
    var disk = jsonEncode([first.toJson()]);
    var online = false;
    final deliveries = <FolderPair>[];
    FolderSyncModel start() => model(
        read: () async => disk,
        write: (value) async => disk = value,
        execute: (pair) {
          deliveries.add(pair);
          return Run()..done.complete(pair.peer == 'b' && !online
              ? {'error': 'offline'} : {'defined': true});
        });
    final owner = start();
    await owner.load(schedule: false);
    final edited = first.copyWith(participants: [me, a]);
    await owner.save(edited);
    await Future<void>.delayed(Duration.zero);
    await expectLater(owner.save(first.copyWith(paused: false)), throwsFormatException);
    await owner.save(owner.folders.single.copyWith(name: 'Renamed'));
    await Future<void>.delayed(Duration.zero);
    expect((jsonDecode(disk) as List).single['pending_removals'], ['b']);
    expect(disk, isNot(contains('/former')));
    owner.dispose();

    deliveries.clear();
    online = true;
    final restarted = start();
    await restarted.load(schedule: false);
    restarted.tick();
    await Future<void>.delayed(Duration.zero);
    expect(deliveries.single.peer, 'b');
    final stop = jsonDecode(deliveries.single.definition!);
    expect(stop['deleted'], isTrue);
    expect(stop['revision'], 3);
    expect(stop['participants'], [me.toJson()]);
    expect(stop.containsKey('pending_removals'), isFalse);
    expect((jsonDecode(disk) as List).single.containsKey('pending_removals'), isFalse);
    restarted.dispose();

    deliveries.clear();
    final acknowledged = start();
    addTearDown(acknowledged.dispose);
    await acknowledged.load(schedule: false);
    acknowledged.tick();
    await Future<void>.delayed(Duration.zero);
    expect(deliveries.map((pair) => pair.peer), ['a']);
  });

  test('two busy data rounds allow a third folder to deliver its removal',
      () async {
    var raw = jsonEncode([
      folder(id: 'first', local: '/first').toJson(),
      folder(id: 'second', local: '/second').toJson(),
      folder(owner: 'me', paused: true, local: '/third')
          .copyWith(pendingRemovals: ['former'])
          .toJson(local: true),
    ]);
    final requests = <FolderPair>[];
    final m = model(read: () async => raw, write: (value) async => raw = value,
        execute: (pair) {
          requests.add(pair);
          return Run();
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    expect(requests.map((pair) => pair.folderId), ['first', 'second', 'team']);
    expect(requests.last.peer, 'former');
    expect(jsonDecode(requests.last.definition!)['deleted'], isTrue);
  });

  test('a record pushed by another owner starts this host without editing it',
      () async {
    var raw = '';
    final runs = <Run>[];
    final requests = <Map<String, dynamic>>[];
    final m = model(
        read: () async => raw,
        execute: (pair) {
          requests.add(pair.request);
          final run = Run();
          runs.add(run);
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    expect(m.folders, isEmpty);
    raw = jsonEncode([folder().toJson()]);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    await Future<void>.delayed(Duration.zero);
    expect(m.folders, hasLength(1));
    expect(m.folders.single.owner, 'other');
    expect(runs, isNotEmpty);
    expect(requests.first['folder_id'], 'team');
    expect(runs.first.done.isCompleted, isFalse);
  });

  test('legacy one-peer records migrate into replicated folders', () async {
    final legacy = jsonEncode([
      {
        'id': 'old',
        'peer': '521851960',
        'name': 'Flight logs',
        'local_root': Directory.systemTemp.path,
        'remote_root': r'C:\Field\Logs',
        'mode': 'both',
        'interval': 30,
        'paused': true,
        'deletions': false,
      }
    ]);
    final migrated = migrateLegacyFolders(legacy, 'me');
    final m = model(read: () async => migrated);
    await m.load(schedule: false);
    addTearDown(m.dispose);
    expect(m.folders.single.owner, 'me');
    expect(m.folders.single.participants.map((target) => target.peer),
        ['me', '521851960']);
    expect(m.folders.single.participants.last.root, r'C:\Field\Logs');
    expect(m.folders.single.paused, isTrue);
  });

  test('the first folder-list format migrates too', () async {
    final first = jsonEncode([
      {
        'id': 'first',
        'name': 'Team',
        'local_root': Directory.systemTemp.path,
        'mode': 'both',
        'interval': 60,
        'paused': false,
        'deletions': false,
        'targets': [
          {'peer': 'one', 'root': r'C:\One'},
          {'peer': 'two', 'root': '/home/me/two'},
        ],
      }
    ]);
    final m = model(read: () async => migrateFirstFolders(first, 'me'));
    await m.load(schedule: false);
    addTearDown(m.dispose);
    expect(m.folders.single.participants.map((target) => target.peer),
        ['me', 'one', 'two']);
  });

  test('removal sends only the tombstone and retries peers until acknowledged', () async {
    var persisted = jsonEncode([folder(owner: 'me').toJson()]);
    var clock = DateTime(2026);
    final peers = <String>[];
    FolderSyncRun receive(FolderPair pair) {
      final definition = jsonDecode(pair.definition!);
      expect(definition['deleted'], isTrue);
      expect(definition['revision'], 2);
      peers.add(pair.peer);
      final run = Run();
      run.done.complete(peers.length == 1 ? {'error': 'offline'} : {'defined': true});
      return run;
    }
    final m = model(read: () async => persisted, write: (value) async => persisted = value,
        now: () => clock, execute: receive);
    await m.load(schedule: false);
    addTearDown(m.dispose);
    await m.remove('team');
    expect(m.folders, isEmpty);
    final records = jsonDecode(persisted) as List;
    expect(records.single['deleted'], isTrue);
    expect(records.single['revision'], 2);
    expect(m.pendingDefinitions('team'), 2);
    await Future<void>.delayed(Duration.zero);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(peers, ['other', 'third']);
    expect(m.pendingDefinitions('team'), 1);
    final unfinished = model(read: () async => persisted, execute: receive);
    await unfinished.load(schedule: false);
    expect(unfinished.pendingDefinitions('team'), 1);
    unfinished.dispose();
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(peers, hasLength(2));
    clock = clock.add(const Duration(seconds: 30));
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(peers, ['other', 'third', 'other']);
    expect(m.pendingDefinitions('team'), 0);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(peers, hasLength(3));

    final restarted = model(read: () async => persisted, execute: receive);
    addTearDown(restarted.dispose);
    await restarted.load(schedule: false);
    expect(restarted.folders, isEmpty);
    expect(restarted.pendingDefinitions('team'), 0);
    restarted.tick();
    await Future<void>.delayed(Duration.zero);
    expect(peers, hasLength(3));
  });

  test('a failed record delivery backs off up to five minutes', () async {
    var clock = DateTime(2026);
    final attempts = <DateTime>[];
    final me = SyncTarget(peer: 'me', root: Directory.systemTemp.path);
    const other = SyncTarget(peer: 'other', root: r'C:\Other\Team');
    final m = model(
        read: () async => jsonEncode([
              folder(owner: 'me', paused: true, participants: [me, other])
                  .toJson()
            ]),
        now: () => clock,
        execute: (_) {
          attempts.add(clock);
          final run = Run();
          run.done.complete({'error': 'offline'});
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    Future<void> tickAt(Duration elapsed) async {
      clock = DateTime(2026).add(elapsed);
      m.tick();
      await Future<void>.delayed(Duration.zero);
    }

    await tickAt(const Duration(seconds: 0));
    expect(attempts, hasLength(1));
    await tickAt(const Duration(seconds: 29));
    expect(attempts, hasLength(1));
    await tickAt(const Duration(seconds: 30));
    expect(attempts, hasLength(2));
    await tickAt(const Duration(seconds: 89));
    expect(attempts, hasLength(2));
    await tickAt(const Duration(seconds: 90));
    expect(attempts, hasLength(3));
    await tickAt(const Duration(seconds: 210));
    expect(attempts, hasLength(4));
    await tickAt(const Duration(seconds: 450));
    expect(attempts, hasLength(5));
    await tickAt(const Duration(seconds: 749));
    expect(attempts, hasLength(5));
    await tickAt(const Duration(seconds: 750));
    expect(attempts, hasLength(6));
    await tickAt(const Duration(seconds: 1049));
    expect(attempts, hasLength(6));
    await tickAt(const Duration(seconds: 1050));
    expect(attempts, hasLength(7));
  });

  test('a returning participant gets a paused record immediately', () async {
    var clock = DateTime(2026);
    var attempts = 0;
    final me = SyncTarget(peer: 'me', root: Directory.systemTemp.path);
    const other = SyncTarget(peer: 'other', root: r'C:\Other\Team');
    final m = model(
        read: () async => jsonEncode([
              folder(owner: 'me', paused: true, participants: [me, other])
                  .toJson()
            ]),
        now: () => clock,
        execute: (_) {
          attempts++;
          final run = Run();
          run.done.complete({'error': 'offline'});
          return run;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(attempts, 1);
    clock = clock.add(const Duration(seconds: 30));
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(attempts, 2);
    clock = clock.add(const Duration(seconds: 20));
    m.peerCameOnline('other');
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(attempts, 3);
  });

  test('extra local roots mirror the primary directory locally', () async {
    final primary = Directory.systemTemp.createTempSync('nd-sync-primary').path;
    final mirror = Directory.systemTemp.createTempSync('nd-sync-mirror').path;
    addTearDown(() {
      Directory(primary).deleteSync(recursive: true);
      Directory(mirror).deleteSync(recursive: true);
    });
    final raw = jsonEncode([
      SyncFolder(
          id: 'mirror',
          name: 'Mirror',
          owner: 'me',
          revision: 1,
          participants: [SyncTarget(peer: 'me', root: primary)],
          localRoots: [mirror],
          interval: 30).toJson()
    ]);
    final pairs = <FolderPair>[];
    final m = model(
        read: () async => raw,
        localExecute: (pair) {
          pairs.add(pair);
          return Run()..done.complete(<String, dynamic>{'sent': 0});
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(pairs, hasLength(1));
    expect(pairs.single.local, isTrue);
    expect(pairs.single.localRoot, primary);
    expect(pairs.single.remoteRoot, mirror);
    expect(pairs.single.mode, 'both');
    expect(pairs.single.peer, 'local:$mirror');
  });

  test('local mirror roots must be absolute and unique', () {
    SyncFolder record(List<String> roots) => SyncFolder(
        id: 'mirror',
        name: 'Mirror',
        owner: 'me',
        revision: 1,
        participants: [SyncTarget(peer: 'me', root: Directory.systemTemp.path)],
        localRoots: roots);
    expect(() => record([r'relative\path']).validate(), throwsFormatException);
    expect(() => record([r'C:\Mirror', r'C:\Mirror']).validate(),
        throwsFormatException);
  });

  test('a mirror root overlapping the primary root is rejected', () async {
    final primary = Directory.systemTemp.createTempSync('nd-sync-overlap').path;
    addTearDown(() => Directory(primary).deleteSync(recursive: true));
    final m = model(read: () async => '[]');
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await expectLater(
        m.save(SyncFolder(
            id: 'overlap',
            name: 'Overlap',
            owner: 'me',
            revision: 1,
            participants: [SyncTarget(peer: 'me', root: primary)],
            localRoots: ['$primary/nested'])),
        throwsFormatException);
  });

  test('a failed write keeps the previous folders', () async {
    var persisted = '';
    var reject = false;
    final m = model(
        read: () async => persisted,
        write: (value) async {
          if (reject) throw StateError('disk');
          persisted = value;
        });
    await m.load(schedule: false);
    await m.save(folder(owner: 'me', paused: true));
    reject = true;
    await expectLater(m.remove('team'), throwsStateError);
    expect(m.folders, hasLength(1));
    m.dispose();
  });

  test('a synchronous execute failure still leaves the target idle', () async {
    final m = model(
        read: () async => jsonEncode([folder().toJson()]),
        execute: (_) => throw StateError('cannot start'));
    await m.load(schedule: false);
    addTearDown(m.dispose);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    final target = m.targetStatus('team', 'other');
    expect(target.busy, isFalse);
    expect(target.failed, isTrue);
    expect(m.folderStatus('team').busy, isFalse);
    expect(m.folderStatus('team').failed, isTrue);
    expect(target.message, contains('cannot start'));
  });

  test('a file event starts a round without waiting for the interval', () async {
    final events = StreamController<FileSystemEvent>();
    addTearDown(events.close);
    final runs = <Run>[];
    final m = model(
        read: () async => jsonEncode([
              folder(participants: const [
                SyncTarget(peer: 'other', root: r'C:\Other'),
                SyncTarget(peer: 'me', root: r'C:\Me'),
              ]).toJson()
            ]),
        execute: (_) {
          final run = Run();
          runs.add(run);
          return run;
        },
        watch: (_) => events.stream,
        debounce: Duration.zero);
    addTearDown(m.dispose);
    await m.load(schedule: false);
    events.add(FileSystemCreateEvent('C:\\Me\\new.txt', false));
    await Future<void>.delayed(Duration.zero);
    await Future<void>.delayed(Duration.zero);
    expect(runs, hasLength(1));
    runs.single.done.complete({});
    await Future<void>.delayed(Duration.zero);
  });

  test('a skipped round retries before the idle interval', () async {
    final clock = DateTime(2026);
    final runs = <Run>[];
    final m = model(
        read: () async => jsonEncode([folder().toJson()]),
        execute: (_) {
          final run = Run();
          runs.add(run);
          return run;
        },
        now: () => clock);
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    runs.single.done.complete({'skipped': true});
    await Future<void>.delayed(Duration.zero);
    runs.last.done.complete({'skipped': true});
    await Future<void>.delayed(Duration.zero);
    expect(m.folderStatus('team').next,
        clock.add(const Duration(seconds: 5)));
  });

  testWidgets('a single deletion is confirmed by the scheduler without another event or click',
      (tester) async {
    final start = DateTime(2026);
    final clock = tester.binding.clock;
    final origin = clock.now();
    final events = StreamController<FileSystemEvent>.broadcast();
    final calls = <FolderPair>[];
    final shared = folder().copyWith(interval: 300);
    final m = model(
      read: () async => jsonEncode([shared.toJson()]),
      now: () => start.add(clock.now().difference(origin)),
      watch: (_) => events.stream,
      execute: (pair) {
        calls.add(pair);
        return Run()..done.complete(calls.length <= 2
            ? <String, dynamic>{}
            : calls.length <= 4
                ? {'held': 1, 'recheck': true}
                : calls.length <= 6 ? {'deleted': 1} : {});
      },
    );
    try {
      await m.load();
      await tester.pump();
      expect(calls, hasLength(2));
      events.add(FileSystemDeleteEvent('report.docx', false));
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      expect(calls, hasLength(4));
      expect(m.folderStatus('team').message, contains('待核对'));
      await tester.pump(const Duration(seconds: 5));
      await tester.pump(const Duration(seconds: 5));
      expect(calls.skip(4).map((p) => p.peer), containsAll(['other', 'third']));
      await tester.pump(const Duration(seconds: 5));
      expect(m.folderStatus('team').message, contains('同步已完成'));
    } finally {
      m.dispose();
      unawaited(events.close());
    }
  });

  test('online replicas get the next change ahead of an unreachable replica', () async {
    var time = DateTime(2026);
    final calls = <String>[];
    final m = model(
        read: () async => jsonEncode([folder().toJson()]),
        now: () => time,
        execute: (p) {
          calls.add(p.peer);
          return Run()..done.complete(p.peer == 'other' ? {'error': 'offline'} : {});
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    await Future<void>.delayed(Duration.zero);
    time = m.folderStatus('team').next!;
    m.tick();
    await Future<void>.delayed(Duration.zero);
    expect(calls, ['other', 'third', 'third', 'other']);
    time = time.add(const Duration(seconds: 1));
    m.peerCameOnline('other');
    expect(m.folderStatus('team').next, time);
  });

  test('a watcher that errors is recreated on the next tick', () async {
    final controllers = <StreamController<FileSystemEvent>>[];
    var subscribed = 0;
    final runs = <Run>[];
    final m = model(
        read: () async => jsonEncode([
              folder(participants: const [
                SyncTarget(peer: 'other', root: r'C:\Other'),
                SyncTarget(peer: 'me', root: r'C:\Me'),
              ]).toJson()
            ]),
        execute: (_) {
          final run = Run();
          runs.add(run);
          return run;
        },
        watch: (_) {
          subscribed++;
          final controller = StreamController<FileSystemEvent>();
          controllers.add(controller);
          return controller.stream;
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    expect(subscribed, 1);
    controllers.first.addError(StateError('buffer overflow'));
    await Future<void>.delayed(Duration.zero);
    m.tick();
    expect(subscribed, 2);
    runs.single.done.complete({});
    await Future<void>.delayed(Duration.zero);
  });

  test('a change during a zero-work round still starts a follow-up round',
      () async {
    final events = StreamController<FileSystemEvent>();
    addTearDown(events.close);
    final runs = <Run>[];
    final m = model(
        read: () async => jsonEncode([
              folder(participants: const [
                SyncTarget(peer: 'other', root: r'C:\Other'),
                SyncTarget(peer: 'me', root: r'C:\Me'),
              ]).toJson()
            ]),
        execute: (_) {
          final run = Run();
          runs.add(run);
          return run;
        },
        watch: (_) => events.stream,
        debounce: Duration.zero);
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    events.add(FileSystemCreateEvent('C:\\Me\\new.txt', false));
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(runs, hasLength(1), reason: 'the event waits for the running round');
    runs.single.done.complete({});
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(runs, hasLength(2), reason: 'one confirmation round is still due');
    runs.last.done.complete({});
    await Future<void>.delayed(Duration.zero);
  });
}
