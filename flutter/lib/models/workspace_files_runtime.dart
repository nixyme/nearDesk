import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter_hbb/common.dart' show gFFI;
import 'package:get/get.dart';
import 'folder_sync_model.dart';
import 'folder_sync_access.dart';
import 'model.dart';
import 'platform_model.dart';
import 'session_reconnect.dart';
import 'contact_release.dart';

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

FolderSyncModel createFolderSyncModel({String Function(String peer)? peerHostname}) => FolderSyncModel(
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
    execute: NativeFolderSyncRun.new);

class NativeFolderSyncRun extends FolderSyncRun {
  final FolderPair? _pair;
  final String _peer;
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
  NativeFolderSyncRun._(this._peer, this._pair) { _result = _execute(); }
  @override
  Future<Map<String, dynamic>> get result => _result;

  Future<Map<String, dynamic>> _execute() async {
    try {
      final attempt = _attempt = await FolderSyncAccess.instance.begin(_peer);
      if (_closed) throw StateError('同步已取消');
      Get.put<FFI>(_ffi, tag: 'folder-sync-${_ffi.sessionId}');
      _registered = true;
      _ffi.backgroundFileTask = true;
      _ffi.backgroundReleaseCheck = _pair == null;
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
      if (pair == null) {
        return await contactReleaseChecks.check(_peer, _ffi.ffiModel.pi.contactRelease, _ffi.sessionId);
      }
      final reply = await bind.sessionGetCommon(
          sessionId: _ffi.sessionId,
          key: 'workspace-sync',
          param: jsonEncode(pair.request));
      if (_failure != null) throw StateError(_failure!);
      if (reply == null || reply.isEmpty) throw StateError('同步连接已关闭');
      if (Platform.isWindows && !_closed) {
        await contactReleaseChecks.check(_peer, _ffi.ffiModel.pi.contactRelease, _ffi.sessionId);
      }
      return Map<String, dynamic>.from(jsonDecode(reply));
    } finally {
      _attempt?.finish();
      cancel();
      if (_registered) await Get.delete<FFI>(tag: 'folder-sync-${_ffi.sessionId}');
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
    _ffi.onWorkspaceSyncProgress = null;
    if (!_ffi.backgroundReleaseCheck) unawaited(_ffi.fileModel.close());
    unawaited(_ffi.close());
  }
}
