// Run with the project's Windows Dart SDK and flutter/.dart_tool/package_config.json.
// Arguments: peer ID, remote scratch parent, local results parent, minutes, [test fixture directory].
import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/session_reconnect.dart';
import 'package:path/path.dart' as path;
import 'package:uuid/uuid.dart';

typedef Row = Map<String, dynamic>;

String join(String parent, String child) =>
    parent.endsWith(r'\') ? '$parent$child' : '$parent\\$child';

class SessionEnded implements Exception {
  final String kind;
  final String detail;
  SessionEnded(this.kind, this.detail);
}

Rustdesk startClient(String install) {
  final dll = DynamicLibrary.open(join(install, 'neardesk.dll'));
  final core = dll.lookupFunction<
      Pointer<Pointer<Int8>> Function(Pointer<Int32>),
      Pointer<Pointer<Int8>> Function(
          Pointer<Int32>)>('rustdesk_core_main_args');
  final release = dll.lookupFunction<
      Void Function(Pointer<Pointer<Int8>>, Int32),
      void Function(Pointer<Pointer<Int8>>, int)>('free_c_args');
  final count = calloc<Int32>();
  try {
    final args = core(count);
    if (args != nullptr) release(args, count.value);
  } finally {
    calloc.free(count);
  }
  final client = RustdeskImpl(dll);
  if (client.mainGetAppNameSync() != 'NearDesk') {
    throw StateError('The installed NearDesk identity is required');
  }
  return client;
}

String safeReason(String text) {
  final safe =
      text.replaceAll(RegExp(r'\b(?:\d+\.){3}\d+(?::\d+)?'), '[address]');
  return safe.substring(0, min(safe.length, 320));
}

class Sample {
  final Rustdesk client;
  final String peer, mode, remote, run;
  final int round;
  final id = Uuid().v4obj();
  final clock = Stopwatch();
  final login = Completer<Row>();
  final directoryCreated = Completer<String>();
  final end = Completer<SessionEnded>();
  final Row result = {};
  final rtt = <int>[];
  final retry = FolderSyncLoginRetry();
  Sample(this.client, this.peer, this.mode, this.remote, this.run, this.round);

  Future<T> observe<T>(Future<T> work, int seconds) =>
      Future.any([work, end.future.then<T>((e) => throw e)])
          .timeout(Duration(seconds: seconds));

  void stopped(String kind, String reason) {
    if (!end.isCompleted) end.complete(SessionEnded(kind, safeReason(reason)));
  }

  void event(EventToUI msg) {
    if (msg is EventToUI_Rgba) {
      client.sessionNextRgba(sessionId: id, display: msg.field0);
      return;
    }
    if (msg is! EventToUI_Event) return;
    final e = jsonDecode(msg.field0) as Row;
    switch (e['name']) {
      case 'connection_ready':
        result['transport_ms'] = clock.elapsedMilliseconds;
        result['transport'] = e['stream_type'];
        result['secure'] = e['secure'] == 'true';
        result['direct'] = e['direct'] == 'true';
        break;
      case 'peer_info':
        if (!login.isCompleted) {
          retry.finish();
          result['login_ms'] = clock.elapsedMilliseconds;
          result['peer_reported_version'] = e['version'];
          login.complete(e);
        }
        break;
      case 'msgbox':
        final type = e['type']?.toString() ?? '';
        final reason = (e['text'] ?? e['title'] ?? type).toString();
        // Limit both modes to the same single pre-login retry for comparison.
        if (!login.isCompleted &&
            retry.handle(e, () {
              result['retry_ms'] = clock.elapsedMilliseconds;
              unawaited(client
                  .sessionReconnect(sessionId: id, forceRelay: false)
                  .catchError((Object error) =>
                      stopped('client_error', error.toString())));
            })) {
          result['first_error'] = safeReason(reason);
          result['first_error_ms'] = clock.elapsedMilliseconds;
          return;
        }
        if (type.contains('password') ||
            type.contains('2fa') ||
            type.contains('insecure') ||
            type == 'wait-remote-accept-nook') {
          stopped('approval_required', type);
        } else if (type.contains('error')) {
          final denied = e['title'] == 'Login Error' ||
              RegExp(r'permission|not allowed|disabled|denied',
                      caseSensitive: false)
                  .hasMatch(reason);
          stopped(denied ? 'refused' : 'connection_error', reason);
        }
        break;
      case 'job_done':
      case 'job_error':
        if (e['id'].toString() == '1' && !directoryCreated.isCompleted) {
          directoryCreated.complete(e['name'] == 'job_done'
              ? ''
              : e['err']?.toString() ?? 'mkdir failed');
        }
        break;
      case 'update_quality_status':
        final delay = int.tryParse(e['delay']?.toString() ?? '');
        if (delay != null && delay > 0) rtt.add(delay);
        break;
    }
  }

  Future<void> files() async {
    final sent = Directory(join(run, 'send'))..createSync(recursive: true);
    final received = Directory(join(run, 'receive'))
      ..createSync(recursive: true);
    final name = '密文-${List.filled(128, 'a').join()}.bin';
    final random = Random(round);
    final data = <String, List<int>>{
      name: Uint8List.fromList(
          List.generate(256 * 1024, (_) => random.nextInt(256))),
      r'子目录\sample.dat': utf8.encode('NearDesk soak round $round\u0000'),
      'empty.bin': [],
    };
    for (final f in data.entries) {
      final file = File(join(sent.path, f.key));
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(f.value);
    }
    // The run owns a fresh UUID directory. Once creation is acknowledged it is reused
    // across rounds so a long test does not accumulate remote folders or sync histories.
    final marker = File(join(run, 'remote-created'));
    if (!marker.existsSync()) {
      await client.sessionCreateDir(
          sessionId: id, actId: 1, path: remote, isRemote: true);
      final error = await observe(directoryCreated.future, 15);
      if (error.isNotEmpty) throw StateError(error);
      marker.createSync();
    }
    for (final mode in ['send', 'receive']) {
      final reply = await observe(
          client.sessionGetCommon(
              sessionId: id,
              key: 'workspace-sync',
              param: jsonEncode({
                'local_root': mode == 'send' ? sent.path : received.path,
                'remote_root': remote,
                'mode': mode,
                'deletions': false,
              })),
          90);
      if (reply == null || reply.isEmpty) {
        throw StateError('folder-sync unavailable');
      }
      final report = jsonDecode(reply) as Row;
      if (report['error'] != null) throw StateError(report['error'].toString());
      if (report['conflicts'] != 0) {
        throw StateError('unexpected fixture conflict');
      }
      result['${mode}_files'] = report[mode == 'send' ? 'sent' : 'received'];
      result['${mode}_bytes'] = report['bytes'];
      result['${mode}_complete_ms'] = clock.elapsedMilliseconds;
    }
    final (originalDirs, originals) = fixtureTree(sent);
    final (receivedDirs, copies) = fixtureTree(received);
    if (receivedDirs.length != originalDirs.length ||
        !receivedDirs.containsAll(originalDirs)) {
      throw StateError(
          'received directory tree mismatch (${originalDirs.length} expected, ${receivedDirs.length} present)');
    }
    if (originals.length != copies.length) {
      throw StateError('unexpected receive directory contents');
    }
    var bytes = 0;
    for (final entry in originals.entries) {
      final copy = copies[entry.key];
      if (copy == null || entry.value.lengthSync() != copy.lengthSync()) {
        throw StateError('received name or length mismatch');
      }
      final reader = copy.openSync();
      try {
        await for (final chunk in entry.value.openRead()) {
          final block = reader.readSync(chunk.length);
          if (block.length != chunk.length) throw StateError('short read');
          for (var i = 0; i < chunk.length; i++) {
            if (block[i] != chunk[i]) {
              throw StateError('received byte mismatch');
            }
          }
        }
      } finally {
        reader.closeSync();
      }
      bytes += copy.lengthSync();
    }
    result['verified_files'] = originals.length;
    result['verified_directories'] = originalDirs.length;
    result['verified_bytes'] = bytes;
  }

  Future<Row> execute() async {
    result.addAll({
      'round': round,
      'mode': mode,
      'started_ms': DateTime.now().millisecondsSinceEpoch
    });
    clock.start();
    final error = client.sessionAddSync(
        sessionId: id,
        id: peer,
        isFileTransfer: mode == 'file',
        isViewCamera: false,
        isPortForward: false,
        isRdp: false,
        isTerminal: false,
        switchUuid: '',
        forceRelay: false,
        password: '',
        isSharedPassword: false);
    if (error.isNotEmpty) {
      return result
        ..addAll({'status': 'client_error', 'reason': safeReason(error)});
    }
    final sub = client.sessionStart(sessionId: id, id: peer).listen(event,
        onDone: () => stopped('closed', 'session stream closed'),
        onError: (Object e) => stopped('stream_error', e.toString()));
    try {
      final info = await observe(login.future, 60);
      if (result['secure'] != true || result['direct'] != true) {
        throw SessionEnded('unverified_path',
            'session did not report an encrypted direct transport');
      }
      if (mode == 'file') {
        await files();
      } else {
        final displays = jsonDecode(info['displays'].toString()) as List;
        final display = int.tryParse(info['current_display'].toString()) ?? -1;
        if (display < 0 || display >= displays.length) {
          throw StateError('no usable remote display');
        }
        await client.sessionRefresh(sessionId: id, display: display);
        await observe(Future<void>.delayed(const Duration(seconds: 25)), 30);
      }
      result['status'] = 'completed';
    } on SessionEnded catch (e) {
      result.addAll({'status': e.kind, 'reason': e.detail});
    } on TimeoutException {
      result['status'] = 'timeout';
    } catch (e) {
      result.addAll(
          {'status': 'operation_error', 'reason': safeReason(e.toString())});
    } finally {
      retry.finish();
      result['elapsed_ms'] = clock.elapsedMilliseconds;
      if (rtt.isNotEmpty) {
        rtt.sort();
        result['rtt_median_ms'] = rtt[rtt.length ~/ 2];
      }
      try {
        await client
            .sessionClose(sessionId: id)
            .timeout(const Duration(seconds: 5));
      } on TimeoutException {
        result['close_timeout'] = true;
      }
      unawaited(sub.cancel());
    }
    return result;
  }
}

(Set<String>, Map<String, File>) fixtureTree(Directory root) {
  final directories = <String>{};
  final files = <String, File>{};
  for (final entity in root.listSync(recursive: true, followLinks: false)) {
    final name = path.relative(entity.path, from: root.path);
    if (entity is Directory) {
      directories.add(name);
    } else if (entity is File) {
      files[name] = entity;
    } else {
      throw StateError('fixtures must be regular files or directories');
    }
  }
  return (directories, files);
}

Row media(File trace, int started) {
  final counts = <String, int>{};
  final first = <String, int>{};
  final arrivals = <(int, int), int>{};
  final delays = <int>[];
  if (trace.existsSync()) {
    for (final line in trace.readAsLinesSync()) {
      final e = jsonDecode(line) as Row;
      final stage = e['stage'];
      if (stage != 'T3' && stage != 'T4' && stage != 'T5') continue;
      counts[stage] = (counts[stage] ?? 0) + 1;
      first.putIfAbsent(stage, () => (e['wall_ms'] as int) - started);
      final key = (e['display'] as int, e['pts'] as int);
      final mono = e['mono_ms'] as int;
      if (stage == 'T3') arrivals[key] = mono;
      if (stage == 'T5') {
        final arrival = arrivals.remove(key);
        if (arrival != null && mono >= arrival) delays.add(mono - arrival);
      }
    }
  }
  delays.sort();
  return {
    'stage_counts': counts,
    'first_stage_ms': first,
    'matched_frames': delays.length,
    if (delays.isNotEmpty)
      'receive_to_ui_p95_ms': delays[(delays.length * 0.95).ceil() - 1],
  };
}

String? installedRelease(String install) {
  final file = File(join(install, r'.neardesk-update\host.json'));
  if (!file.existsSync()) return null;
  final record = jsonDecode(file.readAsStringSync()) as Row;
  final envelope = jsonDecode(record['envelope'] as String) as Row;
  final manifest = jsonDecode(envelope['payload'] as String) as Row;
  return '${manifest['version']}/${manifest['sequence']} (${record['phase']})';
}

Future<void> main(List<String> args) async {
  if (!Platform.isWindows) {
    throw UnsupportedError('Use the Windows Dart SDK on the controller');
  }
  final install = join(Platform.environment['ProgramFiles']!, 'NearDesk');
  if (args.length == 6 && args.first == '--sample') {
    final tag = path.basename(path.normalize(args[4]));
    if (!RegExp(r'^NearDeskWAN-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$')
            .hasMatch(tag) ||
        path.basename(path.normalize(args[3])) != tag ||
        !path.isAbsolute(args[3]) ||
        !path.isAbsolute(args[4]) ||
        !RegExp(r'^[0-9]+$').hasMatch(args[1]) ||
        !const {'desktop', 'file'}.contains(args[2]) ||
        (int.tryParse(args[5]) ?? 0) < 1) {
      throw ArgumentError(
          'invalid peer, mode or test-owned sample directories');
    }
    final sample = Sample(startClient(install), args[1], args[2], args[3],
        args[4], int.parse(args[5]));
    stdout.writeln(jsonEncode(await sample.execute()));
    await stdout.flush();
    exit(0);
  }
  if ((args.length != 4 && args.length != 5) ||
      !RegExp(r'^[0-9]+$').hasMatch(args[0]) ||
      !RegExp(r'^[A-Za-z]:[\\/]').hasMatch(args[1]) ||
      (int.tryParse(args[3]) ?? 0) <= 0) {
    stderr.writeln(
        'Usage: wan_soak.dart PEER_ID REMOTE_TEMP LOCAL_RESULTS MINUTES [TEST_FIXTURE_DIR]');
    exit(64);
  }
  final root = Directory(args[2]).absolute..createSync(recursive: true);
  final tag = 'NearDeskWAN-${Uuid().v4()}';
  final run = Directory(join(root.path, tag))..createSync();
  if (args.length == 5) {
    final source = Directory(Directory(args[4]).resolveSymbolicLinksSync());
    // Only the directory explicitly supplied by the operator is sent to the test peer.
    final destination = Directory(join(run.path, r'send\fixtures'));
    final runPath = run.resolveSymbolicLinksSync();
    if (path.equals(source.path, runPath) ||
        path.isWithin(source.path, runPath)) {
      throw ArgumentError('results and fixture source must be separate');
    }
    for (final entity in source.listSync(recursive: true, followLinks: false)) {
      final target =
          join(destination.path, path.relative(entity.path, from: source.path));
      if (entity is Directory) {
        Directory(target).createSync(recursive: true);
      } else if (entity is File) {
        File(target).parent.createSync(recursive: true);
        entity.copySync(target);
      } else {
        throw ArgumentError('fixture source contains a link');
      }
    }
  }
  final remote = join(args[1], tag);
  final receipt = File(join(run.path, 'rounds.jsonl'));
  final release = installedRelease(install);
  File(join(run.path, 'run.json')).writeAsStringSync(jsonEncode({
    'peer': args[0],
    'remote_fixture': remote,
    'minutes': int.parse(args[3]),
    'desktop_seconds_after_login': 25,
    'extra_negotiations_before_login': 1,
    'session_client': install,
    'local_release_at_start': release,
  }));
  stdout.writeln('Results: ${run.path}');
  final elapsed = Stopwatch()..start();
  final modes = ['desktop', 'file'];
  var next = 0;
  var round = 0;
  final totals = <String, int>{};
  final passed = <String, int>{};
  final recovered = <String, int>{};
  final statuses = <String, int>{};
  var verificationFailed = false;
  while (elapsed.elapsed < Duration(minutes: int.parse(args[3])) &&
      modes.isNotEmpty) {
    final mode = modes[next % modes.length];
    final trace = File(join(run.path, 'video-${++round}.jsonl'));
    final proc = await Process.start(Platform.resolvedExecutable, [
      ...Platform.executableArguments,
      Platform.script.toFilePath(),
      '--sample',
      args[0],
      mode,
      remote,
      run.path,
      '$round',
    ], environment: {
      'RUSTDESK_APP_NAME': 'NearDesk',
      'RUSTDESK_VIDEO_INSTRUMENT': trace.path,
      'PATH': '$install;${Platform.environment['PATH']}',
    });
    final lines = proc.stdout
        .transform(utf8.decoder)
        .transform(const LineSplitter())
        .where((s) => s.startsWith('{"round":'))
        .toList();
    final errors = proc.stderr.drain<void>();
    // A stuck native call must not prevent later rounds or leave a worker unaccounted for.
    final code = await proc.exitCode.timeout(const Duration(seconds: 260),
        onTimeout: () async {
      proc.kill();
      return await proc.exitCode.timeout(const Duration(seconds: 5));
    });
    await errors;
    final output = await lines;
    final Row row = output.isEmpty
        ? {'round': round, 'mode': mode, 'status': 'worker_error'}
        : jsonDecode(output.last);
    row['worker_exit'] = code;
    if (mode == 'desktop' && row['started_ms'] is int) {
      row.addAll(media(trace, row['started_ms']));
      if (row['status'] == 'completed' &&
          (row['stage_counts']['T5'] ?? 0) == 0) {
        row['status'] = 'no_video_submission';
      }
    }
    receipt.writeAsStringSync('${jsonEncode(row)}\n',
        mode: FileMode.append, flush: true);
    stdout.writeln('$round $mode ${row['status']} (${row['elapsed_ms']} ms)');
    final status = row['status'] as String;
    statuses[status] = (statuses[status] ?? 0) + 1;
    totals[mode] = (totals[mode] ?? 0) + 1;
    if (row['status'] == 'completed') {
      passed[mode] = (passed[mode] ?? 0) + 1;
      if (row['retry_ms'] != null) recovered[mode] = (recovered[mode] ?? 0) + 1;
    }
    if (code != 0 ||
        !const {
          'completed',
          'connection_error',
          'stream_error',
          'closed',
          'timeout'
        }.contains(status)) {
      verificationFailed = true;
    }
    if (code != 0 ||
        status == 'worker_error' ||
        status == 'client_error' ||
        status == 'operation_error') {
      break;
    }
    if (row['status'] == 'approval_required') break;
    if (row['status'] == 'refused') {
      modes.remove(mode);
    } else {
      next++;
    }
    if (elapsed.elapsed < Duration(minutes: int.parse(args[3])) &&
        modes.isNotEmpty) {
      await Future<void>.delayed(const Duration(seconds: 4));
    }
  }
  final covered = (passed['desktop'] ?? 0) > 0 && (passed['file'] ?? 0) > 0;
  final finalRelease = installedRelease(install);
  if (finalRelease != release) verificationFailed = true;
  File(join(run.path, 'summary.json')).writeAsStringSync(jsonEncode({
    'rounds': totals,
    'completed': passed,
    'recovered_after_retry': recovered,
    'status_counts': statuses,
    'verification_failed': verificationFailed,
    'both_operations_observed': covered,
    'local_release_at_end': finalRelease,
    'elapsed_ms': elapsed.elapsedMilliseconds,
  }));
  exitCode = covered && !verificationFailed ? 0 : 2;
}
