import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter_hbb/common.dart' show gFFI, isFolderSyncWorker;
import 'package:get/get.dart';
import 'folder_sync_model.dart';
import 'folder_sync_access.dart';
import 'file_model.dart' show FileFetcher;
import 'model.dart';
import 'platform_model.dart';
import 'session_reconnect.dart';
import 'contact_release.dart';
import 'workspace_connections.dart';

Future<String> readFolderSyncRecords({
  required Future<String> Function() deviceId,
  required Future<String> Function() records,
  required String Function(String) option,
  required Future<void> Function(String) importRecords,
}) async {
  final id = await deviceId();
  if (id.isEmpty) throw const FormatException('正在等候本机设备 ID');
  final current = await records();
  if (current.isNotEmpty) return current;
  final first = option(legacySyncFoldersOption);
  final String migrated;
  if (first.isNotEmpty) {
    migrated = migrateFirstFolders(first, id);
  } else {
    final legacy = option(legacyFolderSyncOption);
    if (legacy.isEmpty) return '';
    migrated = migrateLegacyFolders(legacy, id);
  }
  for (final record in jsonDecode(migrated) as List) {
    SyncFolder.fromJson(Map<String, dynamic>.from(record as Map)).validate();
  }
  await importRecords(migrated);
  final stored = await records();
  if (stored.isEmpty) throw StateError('同步配置尚未保存，将自动重试');
  return stored;
}

int _schedulerGeneration = 0;

FolderSyncModel createFolderSyncModel({String Function(String peer)? peerHostname, bool worker = false}) {
  final generation = ++_schedulerGeneration;
  return FolderSyncModel(
    claimScheduler: !Platform.isWindows ? null : (busy) {
      final acquired = platformFFI.claimSyncScheduler(worker);
      if (worker && !acquired && !busy) exit(0);
      return acquired;
    },
    releaseScheduler: !Platform.isWindows ? null : () {
      if (generation == _schedulerGeneration) platformFFI.releaseSyncScheduler();
    },
    read: () => readFolderSyncRecords(
        deviceId: gFFI.serverModel.getOrFetchDeviceId,
        records: () => bind.mainGetCommon(key: syncFoldersOption),
        option: (key) => bind.mainGetLocalOption(key: key),
        importRecords: (value) => bind.mainSetCommon(key: 'workspace-sync-import', value: value)),
    write: (value, id, expectedRevision) =>
        bind.mainSetCommon(key: 'workspace-sync-edit:$expectedRevision:$id', value: value),
    localId: () => gFFI.serverModel.deviceId,
    updatePending: Platform.isWindows
        ? () => bind.mainGetCommonSync(key: 'workspace-sync-update-pending') == 'Y'
        : null,
    participantHostname: (peer) {
      if (peer != gFFI.serverModel.deviceId) return peerHostname?.call(peer) ?? '';
      try {
        return Platform.localHostname;
      } on OSError {
        return '';
      }
    },
    watch: (root) => Directory(root).watch(recursive: true),
    execute: NativeFolderSyncRun.new,
    localExecute: LocalFolderSyncRun.new);
}

class NativeFolderSyncRun extends FolderSyncRun {
  final FolderPair? _pair;
  final String _peer;
  final Future<void> Function(FileFetcher, bool)? _browse;
  Completer<void>? _browseClosed;
  Future<void>? _closing;
  late final _ffi = FFI(null);
  final _ready = Completer<void>();
  final _loginRetry = FolderSyncLoginRetry();
  Worker? _readyWorker;
  FolderSyncAttempt? _attempt;
  bool _registered = false;
  bool _closed = false;
  String? _failure;
  late final Future<Map<String, dynamic>> _result;
  NativeFolderSyncRun(FolderPair pair) : this._(pair.peer, pair);
  NativeFolderSyncRun.contactRelease(String peer) : this._(peer, null);
  NativeFolderSyncRun.browse(String peer, Future<void> Function(FileFetcher, bool) browse)
      : this._(peer, null, browse);
  NativeFolderSyncRun._(this._peer, this._pair, [this._browse]) { _result = _execute(); }
  @override
  Future<Map<String, dynamic>> get result => _result;

  Future<Map<String, dynamic>> _execute() async {
    try {
      final attempt = _attempt = await FolderSyncAccess.instance.begin(_peer);
      if (_closed) throw StateError('同步已取消');
      Get.put<FFI>(_ffi, tag: 'folder-sync-${_ffi.sessionId}');
      _registered = true;
      _ffi.backgroundFileTask = true;
      _ffi.backgroundReleaseCheck = _pair == null && _browse == null;
      _readyWorker = ever(_ffi.ffiModel.pi.isSet, (ready) {
        if (ready == true && !_ready.isCompleted) {
          _loginRetry.finish();
          attempt.authenticated();
          _ready.complete();
        }
      });
      _ffi.onWorkspaceSyncProgress = (up, down, staged, total) =>
          onProgress?.call(up, down, staged, total);
      _ffi.fileTaskMessage = (event) {
        if (_loginRetry.handle(event, () {
          bind.sessionReconnect(sessionId: _ffi.sessionId, forceRelay: false);
        })) return true;
        final type = event['type']?.toString() ?? '';
        if (type == 'success' || type == 'connecting') return true;
        _failure = attempt.challenge(type, title: event['title']?.toString(),
                text: event['text']?.toString()) ??
            '${event['title'] ?? '文件连接失败'}：${event['text'] ?? type}';
        cancel();
        return true;
      };
      _ffi.start(_peer, isFileTransfer: true);
      await _ready.future.timeout(const Duration(seconds: 60),
          onTimeout: () => throw TimeoutException('连接超时，请确认对方在线并允许文件访问'));
      if (_closed) throw StateError(_failure ?? '同步已取消');
      final pair = _pair;
      final browse = _browse;
      if (browse != null) {
        attempt.finish();
        _browseClosed = Completer<void>();
        await Future.any([_browseClosed!.future,
            browse(_ffi.fileModel.fileFetcher, _ffi.ffiModel.pi.platform == 'Windows')]);
        if (_failure != null) throw StateError(_failure!);
        return {};
      }
      if (pair == null) {
        return await contactReleaseChecks.check(_peer, _ffi.ffiModel.pi.contactRelease, _ffi.sessionId);
      }
      Future<String?> sync() => bind.sessionGetCommon(
          sessionId: _ffi.sessionId,
          key: 'workspace-sync',
          param: jsonEncode(pair.request));
      final reply = isFolderSyncWorker
          ? await sync()
          : await WorkspaceConnections.instance.trackFolderSync(
              _ffi.sessionId.toString(), _peer, sync,
              path: _ffi.qualityMonitorModel.data.path);
      if (_failure != null) throw StateError(_failure!);
      if (reply == null || reply.isEmpty) throw StateError('同步连接已关闭');
      if (Platform.isWindows && !_closed) {
        await contactReleaseChecks.check(_peer, _ffi.ffiModel.pi.contactRelease, _ffi.sessionId);
      }
      return Map<String, dynamic>.from(jsonDecode(reply));
    } finally {
      _attempt?.finish();
      cancel();
      try { await _closing; } finally {
        if (_registered) await Get.delete<FFI>(tag: 'folder-sync-${_ffi.sessionId}');
      }
    }
  }

  @override
  void cancel() {
    if (_closed) return;
    _closed = true;
    _loginRetry.finish();
    _attempt?.finish();
    _readyWorker?.dispose();
    if (!_ready.isCompleted) _ready.complete();
    if (!_registered) return;
    if (_browse != null) {
      _ffi.fileModel.fileFetcher.beginRemoteSession();
      _browseClosed?.complete();
    }
    _ffi.onWorkspaceSyncProgress = null;
    _closing = _closeSession();
  }

  Future<void> _closeSession() async {
    try {
      if (!_ffi.backgroundReleaseCheck) await _ffi.fileModel.close();
    } finally {
      await _ffi.close();
    }
  }
}

/// One local mirror pair: both roots live on this machine, so the round runs in a
/// native worker instead of a file-transfer session. The UI thread only polls it.
///
/// Cancellation does not settle [result] by itself. The run must stay in the
/// scheduler's active table until the native worker has unwound, because the worker
/// holds the pair's non-blocking round lock; settling early would let the replacement
/// round start and be rejected as "folder already syncing" until the old worker
/// reaches its next cancellation check.
class LocalFolderSyncRun extends FolderSyncRun {
  final Completer<Map<String, dynamic>> _completer =
      Completer<Map<String, dynamic>>();
  final String _job;
  bool _cancelRequested = false;
  bool _started = false;
  static int _sequence = 0;

  LocalFolderSyncRun(FolderPair pair)
      : _job = 'local-${DateTime.now().microsecondsSinceEpoch}-${_sequence++}' {
    unawaited(_run(pair));
  }

  Future<void> _run(FolderPair pair) async {
    try {
      await bind.mainSetCommon(
          key: 'workspace-sync-local-start:$_job',
          value: jsonEncode(pair.request));
      _started = true;
      // The start call may sit behind other bridge jobs. A cancel issued before it
      // landed would miss the registry entry and be lost, leaving the worker running
      // after Dart stopped polling, so send it again now that the job exists.
      if (_cancelRequested) {
        try {
          await bind.mainSetCommon(
              key: 'workspace-sync-local-cancel:$_job', value: '1');
        } catch (_) {
          // Keep polling: the worker still owns the round lock and must finish
          // before a replacement round may start.
        }
      }
      final elapsed = Stopwatch()..start();
      int lastUs = 0, lastUp = 0, lastDown = 0;
      while (true) {
        final raw =
            await bind.mainGetCommon(key: 'workspace-sync-local-poll:$_job');
        final value = raw.isEmpty ? null : jsonDecode(raw);
        if (value is Map && value['state'] == 'running') {
          final now = elapsed.elapsedMicroseconds;
          final interval = now - lastUs;
          final up = value['uploaded_bytes'] as int? ?? 0;
          final down = value['downloaded_bytes'] as int? ?? 0;
          if (interval > 0) {
            onProgress?.call((up - lastUp) * 1000000 ~/ interval,
                (down - lastDown) * 1000000 ~/ interval,
                value['staged_bytes'] as int? ?? 0, value['total_bytes'] as int?);
          }
          lastUs = now;
          lastUp = up;
          lastDown = down;
          await Future<void>.delayed(const Duration(milliseconds: 250));
          continue;
        }
        if (value is! Map || value['state'] == 'missing') {
          throw StateError('本机镜像任务已失效，请重试');
        }
        final report = value['report'];
        final result = report is Map
            ? Map<String, dynamic>.from(report)
            : <String, dynamic>{'error': '本机镜像结果无效'};
        if (!_completer.isCompleted) _completer.complete(result);
        return;
      }
    } catch (e) {
      if (!_completer.isCompleted) _completer.completeError(e);
    }
  }

  @override
  Future<Map<String, dynamic>> get result => _completer.future;

  @override
  void cancel() {
    if (_cancelRequested || _completer.isCompleted) return;
    _cancelRequested = true;
    if (_started) {
      unawaited(bind
          .mainSetCommon(key: 'workspace-sync-local-cancel:$_job', value: '1')
          .catchError((Object _) {}));
    }
  }
}
