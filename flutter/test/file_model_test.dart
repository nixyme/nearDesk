import 'dart:async';
import 'dart:convert';

import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:uuid/uuid.dart';

final _sessionId = UuidValue('00000000-0000-0000-0000-000000000000');

class _FakeFFI implements FFI {
  @override
  String id = 'test-peer';
  @override
  UuidValue get sessionId => _sessionId;
  @override
  late final FfiModel ffiModel = FfiModel(WeakReference(this));

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

FileController _createController(FileFetcher fileFetcher) {
  final ffi = _FakeFFI();
  return FileController(
    isLocal: false,
    getSessionID: () => _sessionId,
    rootState: WeakReference(ffi),
    jobController: JobController(() => _sessionId, () => null),
    fileFetcher: fileFetcher,
    getOtherSideDirectoryData: () =>
        DirectoryData(FileDirectory(), DirectoryOptions()),
  );
}

FileDirectory _directory(String path) => FileDirectory()..path = path;

String _directoryJson(String path) => jsonEncode({
      'id': 0,
      'path': path,
      'entries': <Object>[],
    });

class _SentRead {
  final String path;
  final bool includeHidden;

  const _SentRead(this.path, this.includeHidden);
}

class _DeleteController extends FileController {
  final removed = <String>[];
  final cleaned = <String>[];
  final prompts = <String>[];
  String? deniedPath;

  _DeleteController(FileFetcher fetcher)
      : super(
          isLocal: false,
          getSessionID: () => _sessionId,
          rootState: WeakReference(_FakeFFI()),
          jobController: JobController(() => _sessionId, () => null),
          fileFetcher: fetcher,
          getOtherSideDirectoryData: () =>
              DirectoryData(FileDirectory(), DirectoryOptions()),
        );

  @override
  Null get dialogManager => null;

  @override
  Future<(bool, bool)> confirmRemoval(Entry item,
      {Entry? entry, int index = 0, int count = 0}) async {
    prompts.add(entry?.path ?? item.path);
    return (true, true);
  }

  @override
  Future<void> sendRemoveFile(String path, int fileNum, int actId) async {
    removed.add(path);
    selectedItems.clear(); // A listing refresh can reconcile the live selection.
    final receipt = {'id': actId, 'file_num': fileNum};
    if (path == deniedPath) {
      jobController.jobError({...receipt, 'err': 'access denied'});
    } else {
      await jobController.jobDone(receipt);
    }
  }

  @override
  Future<void> sendRemoveEmptyDir(String path, int fileNum, int actId) async {
    cleaned.add(path);
  }

  @override
  Future<bool> refresh() async => true;
}

void main() {
  test('selected directories keep their own confirmations and only successful batches are cleaned', () async {
    late final FileFetcher fetcher;
    fetcher = FileFetcher(() => _sessionId,
        readDirectoryToRemove: (_, id, path, __, ___) async {
      fetcher.tryCompleteTask(jsonEncode({
        'id': id, 'path': path,
        'entries': [
          {'entry_type': 4, 'name': 'a', 'modified_time': 0, 'size': 1},
          {'entry_type': 4, 'name': 'b', 'modified_time': 0, 'size': 1},
        ],
      }), 'false');
    });
    final controller = _DeleteController(fetcher)..deniedPath = '/one/b';
    for (final name in ['one', 'two']) {
      controller.selectedItems.add(Entry()..entryType = 0..name = name..path = '/$name');
    }
    await controller.removeAction(controller.selectedItems);
    expect(controller.prompts, ['/one/a', '/two/a']);
    expect(controller.removed, ['/one/a', '/one/b', '/two/a', '/two/b']);
    expect(controller.cleaned, ['/two']);
    expect(controller.jobController.jobTable.first.state, JobState.error);
  });

  test('deletion receipts match both the job and the file index', () async {
    final jobs = JobController(() => _sessionId, () => null);
    final directory = jobs.addDeleteDirJob(Entry()..path = 'docs', true, 2);
    final other = jobs.addDeleteFileJob(Entry()..path = 'other', false);
    final transfer = jobs.addTransferJob(Entry()..path = 'upload', false);
    var directoryFinished = false;
    final pending = jobs.waitForFileRemoval(directory, 1, () async {}).then((_) {
      directoryFinished = true;
    });
    final unrelated = jobs.waitForFileRemoval(other, 0, () async {});
    await jobs.jobDone({'id': transfer, 'file_num': '1'});
    await jobs.jobDone({'id': directory, 'file_num': '0'});
    await jobs.jobDone({'id': other, 'file_num': 0});
    await unrelated;
    expect(directoryFinished, isFalse);

    final failed = expectLater(pending, throwsA('access denied'));
    jobs.jobError({'id': directory, 'file_num': 1, 'err': 'access denied'});
    await failed;
    expect(directoryFinished, isFalse);
    await jobs.jobDone({'id': directory, 'file_num': '1'});
    expect(jobs.jobTable.first.state, JobState.error);
  });

  test('a delete receipt can arrive during dispatch and close releases all pending waits', () async {
    final jobs = JobController(() => _sessionId, () => null);
    await jobs.waitForFileRemoval(7, 1, () async {
      await jobs.jobDone({'id': '7', 'file_num': '1'});
    });
    final sendError = StateError('dispatch failed');
    await expectLater(jobs.waitForFileRemoval(8, 0, () => throw sendError),
        throwsA(same(sendError)));
    final first = expectLater(jobs.waitForFileRemoval(8, 0, () async {}), throwsStateError);
    final second = expectLater(jobs.waitForFileRemoval(9, 0, () async {}), throwsStateError);
    jobs.clear();
    await Future.wait([first, second]);
  });

  test('remote empty folder transfer and recursive deletion reads accept fast replies', () async {
    late final FileFetcher fetcher;
    fetcher = FileFetcher(() => _sessionId,
        readRemoteEmptyDirs: (_, path, __) async {
          fetcher.tryCompleteEmptyDirsTask(jsonEncode({
            'path': path,
            'empty_dirs': [{'id': 0, 'path': '$path/sub', 'entries': []}]
          }), 'false');
        },
        readDirectoryToRemove: (_, id, path, remote, hidden) async {
          expect(remote, isTrue);
          expect(hidden, isTrue);
          if (path == '/denied') {
            fetcher.tryCompleteRecursiveTaskWithError(id, 'access denied');
          } else {
            fetcher.tryCompleteTask(jsonEncode({'id': id, 'path': path, 'entries': []}), 'false');
          }
        });
    expect((await fetcher.readEmptyDirs('/docs', false, true)).single.path, '/docs/sub');
    expect((await fetcher.fetchDirectoryRecursiveToRemove(17, '/docs', false, true)).path, '/docs');
    await expectLater(fetcher.fetchDirectoryRecursiveToRemove(18, '/denied', false, true),
        throwsA('access denied'));
  });

  test('a new transfer opens the exact requested folder and reuses the session for another', () async {
    final paths = <String>[];
    late final FileFetcher fetcher;
    fetcher = FileFetcher(() => _sessionId, readRemoteDirectory: (_, path, __) async {
      paths.add(path);
      fetcher.tryCompleteTask(_directoryJson(path), 'false');
    });
    final controller = _createController(fetcher);
    controller.options.value.isWindows = true;
    const first = r'D:\工作 文件\A & B';
    const next = r'D:\data\100% #1';
    await controller.requestRemoteFolder('/superseded');
    await controller.requestRemoteFolder(first);
    expect(paths, isEmpty);
    controller.initDirAndHome({'value': _directoryJson(r'C:\Users\me')});
    expect(controller.directory.value.path, isEmpty);
    expect(controller.homePath, r'C:\Users\me');
    await controller.openReadyDirectories('/saved');
    expect(controller.directory.value.path, first);
    await controller.requestRemoteFolder(next);
    expect(paths, [first, next]);
    expect(controller.directory.value.path, next);
    await controller.requestRemoteFolder('//server/share/folder');
    expect(paths.last, '//server/share/folder');
    await controller.openDirectory('/C:');
    expect(paths.last, 'C:\\');
  });

  test('an ordinary transfer still restores its saved directory or opens home', () async {
    final paths = <String>[];
    late final FileFetcher fetcher;
    fetcher = FileFetcher(() => _sessionId, readRemoteDirectory: (_, path, __) async {
      paths.add(path);
      fetcher.tryCompleteTask(_directoryJson(path), 'false');
    });
    for (final saved in ['/saved', '']) {
      final controller = _createController(fetcher)..homePath = '/home';
      await controller.openReadyDirectories(saved);
    }
    expect(paths, ['/saved', '/home']);
  });

  test('a retry for an inaccessible startup folder cannot override a later selection', () async {
    final paths = <String>[];
    late final FileFetcher fetcher;
    fetcher = FileFetcher(() => _sessionId, readRemoteDirectory: (_, path, __) async {
      paths.add(path);
      if (path == '/denied') throw StateError('permission denied');
      fetcher.tryCompleteTask(_directoryJson(path), 'false');
    });
    final controller = _createController(fetcher)..homePath = '/home';
    await controller.requestRemoteFolder('/denied');
    final initial = controller.openReadyDirectories('/saved');
    await Future<void>.delayed(Duration.zero);
    expect(controller.directoryError.value, contains('permission denied'));
    await controller.requestRemoteFolder('/selected');
    await initial;
    expect(paths, ['/denied', '/selected']);
    expect(controller.directory.value.path, '/selected');
  });

  test('directory failures are visible and retry the requested path', () async {
    var fail = true;
    final paths = <String>[];
    late final FileFetcher fetcher;
    fetcher = FileFetcher(() => _sessionId,
        readRemoteDirectory: (_, path, __) async {
      paths.add(path);
      if (fail) throw StateError('permission denied');
      fetcher.tryCompleteTask(_directoryJson(path), 'false');
    });
    final controller = _createController(fetcher);
    controller.directory.value = _directory('/old');
    final first = controller.openDirectory('/wanted');
    expect(controller.loadingDirectory.value, isTrue);
    expect(await first, isFalse);
    expect(controller.loadingDirectory.value, isFalse);
    expect(controller.directoryError.value, contains('permission denied'));
    expect(controller.directory.value.path, '/old');
    fail = false;
    expect(await controller.retryDirectory(), isTrue);
    expect(paths, ['/wanted', '/wanted']);
    expect(controller.directoryError.value, isNull);
    expect(controller.loadingDirectory.value, isFalse);
    expect(controller.directory.value.path, '/wanted');
  });

  test('a fast remote response is matched after registration', () async {
    late final FileFetcher fileFetcher;
    fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, __) {
        fileFetcher.tryCompleteTask(_directoryJson(path), 'false');
        return Future<void>.value();
      },
    );
    final directory = await fileFetcher.fetchDirectory('/fast', false, false);
    expect(directory.path, '/fast');
  });

  test('a send failure fails and removes its registered task', () async {
    final failure = StateError('send failed');
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) => Future<void>.error(failure),
    );
    await expectLater(
      fileFetcher.fetchDirectory('/failed', false, false),
      throwsA(same(failure)),
    );
    expect(fileFetcher.hasPendingRemoteRead('/failed'), isFalse);
  });

  test('a resolved Home path completes the sole empty-path request', () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final home = controller.openDirectory('');
    await Future<void>.delayed(Duration.zero);
    final response = _directoryJson('/home/user');
    controller.initDirAndHome({'value': response});
    expect(controller.homePath, '/home/user');
    expect(controller.directory.value.path, '/initial');
    fileFetcher.tryCompleteTask(response, 'false');
    expect(await home, isTrue);
    expect(controller.directory.value.path, '/home/user');
    expect(sent.single.path, isEmpty);
  });

  test('an automatic response initializes Home without a pending request', () {
    final controller = _createController(FileFetcher(() => _sessionId));

    controller.initDirAndHome({'value': _directoryJson('/home/user')});

    expect(controller.homePath, '/home/user');
    expect(controller.directory.value.path, '/home/user');
  });

  test('an exact path response is not taken by a pending Home request',
      () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final home = fileFetcher.fetchDirectory('', false, false);
    final regular = fileFetcher.fetchDirectory('/regular', false, false);
    await Future<void>.delayed(Duration.zero);
    var homeCompleted = false;
    home.then<void>((_) => homeCompleted = true);

    fileFetcher.tryCompleteTask(_directoryJson('/unmatched'), 'false');
    await Future<void>.delayed(Duration.zero);
    expect(homeCompleted, isFalse);

    fileFetcher.tryCompleteTask(_directoryJson('/regular'), 'false');
    expect((await regular).path, '/regular');
    await Future<void>.delayed(Duration.zero);
    expect(homeCompleted, isFalse);

    fileFetcher.tryCompleteTask(_directoryJson('/home/user'), 'false');
    expect((await home).path, '/home/user');
    expect(sent.map((request) => request.path), ['', '/regular']);
  });

  test('a read error completes the sole pending request', () async {
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final request = fileFetcher.fetchDirectory('/denied', false, false);
    await Future<void>.delayed(Duration.zero);
    final expectation = expectLater(request, throwsA('permission denied'));

    fileFetcher.tryCompleteRemoteTaskWithError('permission denied');

    await expectation;
    expect(fileFetcher.hasPendingRemoteRead('/denied'), isFalse);
  });

  test('same-path requests share the pending read', () async {
    final sent = <_SentRead>[];
    late final FileFetcher fileFetcher;
    fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final first = controller.openDirectory('/same');
    final waiting = controller.openDirectory('/same');

    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.path), ['/same']);
    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect(await first, isTrue);
    await Future<void>.delayed(Duration.zero);

    expect(sent.map((request) => request.path), ['/same']);
    expect(await waiting, isTrue);
    expect(controller.directory.value.path, '/same');
  });

  test('same-path requests with different hidden options are serialized',
      () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );

    final first = fileFetcher.fetchDirectory('/same', false, false);
    final second = fileFetcher.fetchDirectory('/same', false, true);

    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false]);

    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await first).path, '/same');
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false, true]);

    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await second).path, '/same');
  });

  test('session invalidation cancels active and waiting reads', () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final first = fileFetcher.fetchDirectory('/same', false, false);
    final waiting = fileFetcher.fetchDirectory('/same', false, true);
    await Future<void>.delayed(Duration.zero);
    final firstError = expectLater(first, throwsA(isA<StateError>()));
    final waitingError = expectLater(waiting, throwsA(isA<StateError>()));

    fileFetcher.beginRemoteSession();

    await firstError;
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false]);
    await waitingError;
    expect(fileFetcher.hasPendingRemoteRead('/same'), isFalse);
    final replacement = fileFetcher.fetchDirectory('/same', false, true);
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false, true]);
    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await replacement).path, '/same');
  });

  test('a late dispatch failure cannot remove a replacement task', () async {
    final dispatches = <Completer<void>>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) {
        final dispatch = Completer<void>();
        dispatches.add(dispatch);
        return dispatch.future;
      },
    );
    final first = fileFetcher.fetchDirectory('/same', false, false);
    await Future<void>.delayed(Duration.zero);
    final firstError = expectLater(first, throwsA(isA<StateError>()));
    fileFetcher.beginRemoteSession();
    await firstError;

    final replacement = fileFetcher.fetchDirectory('/same', false, false);
    await Future<void>.delayed(Duration.zero);
    expect(dispatches, hasLength(2));
    dispatches.first.completeError(StateError('late dispatch failure'));
    await Future<void>.delayed(Duration.zero);

    expect(fileFetcher.hasPendingRemoteRead('/same'), isTrue);
    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await replacement).path, '/same');
    dispatches.last.complete();
    await Future<void>.delayed(Duration.zero);
  });

  test('navigation ignores stale directory responses', () async {
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final stale = controller.openDirectory('/stale');
    final latest = controller.openDirectory('/latest');
    await Future<void>.delayed(Duration.zero);

    fileFetcher.tryCompleteTask(_directoryJson('/latest'), 'false');
    expect(await latest, isTrue);
    fileFetcher.tryCompleteTask(_directoryJson('/stale'), 'false');
    expect(await stale, isTrue);

    expect(controller.directory.value.path, '/latest');
  });
}
