import 'dart:async';
import 'dart:io';
import 'dart:convert';
import 'package:flutter_hbb/models/model.dart' show FFI;
import 'package:flutter_hbb/models/server_model.dart' show Client, ServerModel;
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/models/cm_file_model.dart';
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/received_files.dart';
import 'package:flutter_hbb/models/quick_transfer_model.dart';
import 'package:flutter_hbb/models/contact_model.dart';

TransferJobSerdeData snapshot({int bytes = 0, int total = 5000000000,
    bool done = false, String error = ''}) => TransferJobSerdeData(
        connId: 1, id: 7, path: 'large.bin', isRemote: false,
        totalSize: total, finishedSize: bytes, transferred: bytes,
        done: done, cancel: false, error: error);

class _EmptyServer extends Fake implements ServerModel {
  @override
  List<Client> get clients => const [];
}

class _Receiver extends Fake implements FFI {
  @override
  final ServerModel serverModel = _EmptyServer();
}

void main() {
  test('queued chat sends in order and records each send once', () async {
    final release = Completer<void>();
    final sent = <String>[];
    final results = <(String, String)>[];
    final queue = QuickTransferChatQueue(
      send: (text) async {
        sent.add(text);
        if (text == 'first') await release.future;
        if (text == 'second') throw StateError('disconnected');
      },
      record: (id, status) => results.add((id, status)),
    );
    queue.add('first', '1');
    final sending = queue.flush();
    queue.add('second', '2');
    queue.add('third', '3');
    await queue.flush();
    expect(sent, ['first']);
    expect(queue.busy, isTrue);
    release.complete();
    await sending;
    expect(results, [('1', 'sent'), ('2', 'failed'), ('3', 'sent')]);
    expect(queue.busy, isFalse);
    queue.add('after disconnect', '4');
    queue.failPending();
    await queue.flush();
    expect(results.last, ('4', 'failed'));
    expect(sent, ['first', 'second', 'third']);
  });

  test('a failed outgoing file shows its reported cause, including a delayed history write', () {
    final row = {'dir': 'out', 'kind': 'file', 'status': 'sending'};
    expect(ContactMessage.fromJson(row, transferResult: 'failed',
        transferStatus: '发送失败：磁盘已满').statusLabel, '发送失败：磁盘已满');
    row['status'] = 'failed';
    expect(ContactMessage.fromJson(row, transferResult: 'failed',
        transferStatus: '发送失败：磁盘已满').statusLabel, '发送失败：磁盘已满');
    expect(ContactMessage.fromJson(row, transferStatus: '发送中').statusLabel, '失败');
  });

  test('only the final receipt completes a transfer and late events leave it complete', () async {
    final controller = JobController(() => throw StateError('unexpected session request'), () => null);
    final id = controller.addTransferJob(Entry()..path = 'receipt.bin'..size = 9, false);
    final job = controller.jobTable.single;
    final progress = {'id': id, 'file_num': 0, 'speed': 2048, 'finished_size': 9};
    controller.tryUpdateJobProgress(progress);
    expect(job.state, JobState.inProgress);
    expect(job.percent, 1);
    expect(await controller.jobDone({'id': id, 'file_num': 0, 'speed': 1024}), isTrue);
    expect(job.state, JobState.done);
    expect(job.finishedSize, 9);
    expect(job.speed, 0);
    controller.tryUpdateJobProgress({...progress, 'finished_size': 1});
    controller.jobError({'id': id, 'file_num': 0, 'err': 'late error'});
    expect(await controller.jobDone({'id': id.toString()}), isFalse);
    controller.resumeJob(id);
    expect(job.state, JobState.done);
    expect(job.finishedSize, 9);
    expect(job.averageSpeed, 1024);
    final other = controller.addTransferJob(Entry()..path = 'second.bin'..size = 9, false);
    controller.jobError({'id': other, 'file_num': 0, 'err': 'disk full'});
    await controller.jobDone({'id': other, 'file_num': 0});
    expect(controller.jobTable.last.state, JobState.error);
  });

  test('a receiver remembers completion before its connection tab opens', () async {
    final receiver = _Receiver();
    final cm = CmFileModel(WeakReference(receiver));
    final finalLog = {'connId': 3, 'id': 81, 'dataSource': 'short.bin',
      'totalSize': 17, 'transferred': 17, 'finishedSize': 17, 'done': true};
    cm.onFileTransferLog({'transfer': jsonEncode(finalLog)});
    cm.onFileTransferLog({'transfer': jsonEncode([{...finalLog, 'done': false, 'finishedSize': 2}])});
    cm.updateCurrentClientId(3);
    await Future<void>.delayed(Duration.zero);
    final job = cm.currentJobTable.single;
    expect(job.state, JobState.done);
    expect(job.finishedSize, 17);
    expect(job.speed, 0);
  });

  test('a completed file retains its own measured average', () {
    final job = JobProgress()..averageSpeed = 131072;
    expect(job.averageLabel, '平均 128.00 KB/s');
    job.clear();
    expect(job.averageLabel, isNull);
  });

  test('a new receiver job samples from first observation even after a long UI uptime', () {
    final job = CmFileLog(sampleTime: 3600000, initialBytes: 4096);
    job.updateTransfer(snapshot(bytes: 8192), 3601000);
    expect(job.speed, 4096);
    job.updateTransfer(snapshot(bytes: 8192), 3602000);
    expect(job.speed, 0);
  });
  test('large transfer stays in progress until explicit completion', () {
    final job = CmFileLog();
    job.updateTransfer(snapshot(bytes: 5000000000), 2000);
    expect(job.finishedSize, 5000000000);
    expect(job.state, JobState.inProgress);
    expect(job.speed, 2500000000);
    job.updateTransfer(snapshot(bytes: 5000000000, done: true), 3000);
    expect(job.state, JobState.done);
    job.updateTransfer(snapshot(bytes: 100), 4000);
    expect(job.state, JobState.done);
    expect(job.finishedSize, 5000000000);
  });

  test('empty files and final write failures require actual results', () {
    final empty = CmFileLog();
    empty.updateTransfer(snapshot(total: 0), 0);
    expect(empty.state, JobState.inProgress);
    empty.updateTransfer(snapshot(total: 0, done: true), 500);
    expect(empty.state, JobState.done);
    final failed = CmFileLog();
    failed.updateTransfer(snapshot(bytes: 5000000000), 2000);
    failed.updateTransfer(snapshot(bytes: 5000000000, error: 'disk full'), 2100);
    expect(failed.state, JobState.error);
    expect(failed.err, 'disk full');
  });

  test('speed uses elapsed time for each transfer', () {
    final first = CmFileLog(), second = CmFileLog();
    first.updateTransfer(snapshot(bytes: 1000), 1000);
    second.updateTransfer(snapshot(bytes: 2000), 2000);
    first.updateTransfer(snapshot(bytes: 4000), 4000);
    second.updateTransfer(snapshot(bytes: 6000), 4000);
    expect(first.speed, 1000);
    expect(second.speed, 2000);
  });

  test('repeated open-directory clicks share one non-blocking launch', () async {
    final directory = Directory.systemTemp.path;
    final ready = Completer<String>();
    var resolutions = 0;
    final launches = <String>[];
    final opener = ReceivedFilesOpener(
      resolve: () { resolutions++; return ready.future; },
      prepare: (_) async {}, launch: (path) async { launches.add(path); });
    final first = opener.open(), second = opener.open();
    expect(identical(first, second), isTrue);
    await Future<void>.delayed(Duration.zero);
    expect(resolutions, 1);
    expect(launches, isEmpty);
    ready.complete(directory);
    await Future.wait([first, second]);
    expect(launches, [directory]);
  });

  test('invalid directory and launch errors remain retryable', () async {
    var directory = 'relative/path', attempts = 0;
    final opener = ReceivedFilesOpener(
      resolve: () async => directory, prepare: (_) async {},
      launch: (_) async {
        attempts++;
        if (attempts == 1) throw const FileSystemException('launch failed');
      });
    await expectLater(opener.open(), throwsA(isA<FileSystemException>()));
    expect(attempts, 0);
    directory = Directory.systemTemp.path;
    await expectLater(opener.open(), throwsA(isA<FileSystemException>()));
    await opener.open();
    expect(attempts, 2);
  });

  test('unavailable directory times out without launching Explorer later', () async {
    final prepared = Completer<void>();
    var launches = 0;
    final opener = ReceivedFilesOpener(
      resolve: () async => Directory.systemTemp.path,
      prepare: (_) => prepared.future, launch: (_) async { launches++; },
      timeout: const Duration(milliseconds: 10));
    await expectLater(opener.open(), throwsA(isA<FileSystemException>()));
    prepared.complete();
    await Future<void>.delayed(Duration.zero);
    expect(launches, 0);
  });
}
