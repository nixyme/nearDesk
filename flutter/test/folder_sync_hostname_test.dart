import 'dart:async';
import 'dart:convert';

import 'package:flutter_hbb/models/folder_sync_model.dart';
import 'package:flutter_test/flutter_test.dart';

class _Run extends FolderSyncRun {
  final done = Completer<Map<String, dynamic>>();
  bool cancelled = false;
  @override
  Future<Map<String, dynamic>> get result => done.future;
  @override
  void cancel() => cancelled = true;
}

const _folder = SyncFolder(
    id: 'work', name: '工作', owner: '1', revision: 4, paused: true,
    participants: [
      SyncTarget(peer: '1', root: '/owner'),
      SyncTarget(peer: '2', root: '/laptop'),
      SyncTarget(peer: '3', root: '/workstation', hostname: 'kept-name'),
    ]);

String _records(SyncFolder folder) => jsonEncode([folder.toJson(local: true)]);
Future<void> _settle() => Future<void>.delayed(Duration.zero);

void main() {
  test('legacy and malformed labels preserve the participant and root', () {
    const legacy = {'peer': '1500395235', 'root': '/data'};
    for (final value in [null, ' 1500395235 ', '1 500 395 235', 123, 'fake\nname', 'fake\u202ename']) {
      final target = SyncTarget.fromJson({...legacy, 'hostname': value});
      expect(target, const SyncTarget(peer: '1500395235', root: '/data'));
      expect(target.toJson(), legacy);
    }
    final target = SyncTarget.fromJson({...legacy, 'hostname': ' DESKTOP-KJ27AL7 '});
    expect(target.hostname, 'DESKTOP-KJ27AL7');
    expect(target.toJson(), {...legacy, 'hostname': 'DESKTOP-KJ27AL7'});
  });

  test('owner refreshes legacy names once and stale offline replies cannot acknowledge the new revision', () async {
    var disk = _records(_folder);
    final names = <String, String>{};
    final writes = <int>[];
    final deliveries = <({FolderPair pair, _Run run})>[];
    final model = FolderSyncModel(
        read: () async => disk,
        write: (value, id, expected) async {
          expect(id, 'work');
          writes.add(expected);
          disk = value;
        },
        execute: (pair) {
          final run = _Run();
          deliveries.add((pair: pair, run: run));
          return run;
        },
        localId: () => '1', participantHostname: (peer) => names[peer] ?? '');
    addTearDown(model.dispose);
    await model.load(schedule: false);
    model.tick();
    await _settle();
    expect(writes, isEmpty);
    expect(deliveries.single.pair.peer, '2');
    names.addAll({'1': 'owner-desktop', '2': 'DESKTOP-KJ27AL7', '3': '3'});
    model.tick();
    await _settle();
    expect(writes, [4]);
    expect(model.folders.single.revision, 5);
    expect(model.folders.single.participants.map((t) => t.hostname),
        ['owner-desktop', 'DESKTOP-KJ27AL7', 'kept-name']);
    expect(deliveries.map((d) => d.pair.peer), ['2', '3']);
    for (final pending in deliveries) {
      expect(jsonDecode(pending.pair.definition!)['revision'], 4);
      pending.run.done.complete({'defined': true});
    }
    await _settle();
    expect(model.pendingDefinitions('work'), 2);
    names['2'] = 'desktop-kj27al7';
    names.remove('1');
    model.tick();
    model.tick();
    await _settle();
    expect(writes, [4]);
    expect(deliveries.skip(2).map((d) => d.pair.peer), ['2', '3']);
    for (final pending in deliveries.skip(2)) {
      final record = SyncFolder.fromJson(jsonDecode(pending.pair.definition!));
      expect(record.revision, 5);
      expect(record.targetFor('2')?.hostname, 'DESKTOP-KJ27AL7');
      pending.run.done.complete({'defined': true});
    }
    await _settle();
    expect(model.pendingDefinitions('work'), 0);
  });

  test('a concurrent owner edit wins and the next tick updates the latest definition', () async {
    var disk = _records(_folder);
    final attempts = <int>[];
    final model = FolderSyncModel(
        read: () async => disk, localId: () => '1',
        participantHostname: (id) => id == '2' ? 'laptop' : '',
        execute: (_) => _Run(),
        write: (value, _, expected) async {
          attempts.add(expected);
          if (attempts.length == 1) {
            disk = _records(_folder.copyWith(name: 'Renamed', revision: 5));
            throw StateError('revision conflict');
          }
          disk = value;
        });
    addTearDown(model.dispose);
    await model.load(schedule: false);
    await model.refreshParticipantHostnames();
    expect(model.folders.single.revision, 4);
    model.tick();
    await _settle();
    expect(attempts, [4, 5]);
    expect(model.folders.single.name, 'Renamed');
    expect(model.folders.single.revision, 6);
    expect(model.folders.single.targetFor('2')?.hostname, 'laptop');
  });

  test('a receiver shows a renamed computer without interrupting the current data round', () async {
    final active = _folder.copyWith(paused: false);
    var disk = _records(active);
    final runs = <_Run>[];
    final writes = <String>[];
    final model = FolderSyncModel(
        read: () async => disk,
        write: (value, _, __) async => writes.add(value),
        localId: () => '2', participantHostname: (_) => 'local-alias',
        execute: (_) {
          final run = _Run();
          runs.add(run);
          return run;
        });
    addTearDown(model.dispose);
    await model.load(schedule: false);
    model.tick();
    await _settle();
    final first = runs.single;
    final revision = active.copyWith(revision: 5, participants: [
      const SyncTarget(peer: '1', root: '/owner', hostname: 'owner-workstation'),
      ...active.participants.skip(1),
    ]);
    disk = _records(revision);
    model.tick();
    await _settle();
    expect(writes, isEmpty);
    expect(model.folders.single.targetFor('1')?.hostname, 'owner-workstation');
    expect(first.cancelled, isFalse);
    expect(model.folderStatus('work').busy, isTrue);
    disk = _records(revision.copyWith(revision: 6, paused: true));
    model.tick();
    await _settle();
    expect(first.cancelled, isTrue);
    expect(model.folderStatus('work').message, '已暂停');
    first.done.complete({'sent': 1});
    await _settle();
  });
}
