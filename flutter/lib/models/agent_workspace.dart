import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/foundation.dart';
import 'package:path/path.dart' as p;
import 'folder_sync_model.dart';
import 'platform_model.dart';
import 'quick_transfer_model.dart';

class AgentWorkspace {
  AgentWorkspace(this.folders, {this.syncOnly = false});
  final FolderSyncModel folders;
  final bool syncOnly;
  final _handling = <String>{};
  StreamSubscription<FileSystemEvent>? _watch;
  Timer? _retry;
  bool _closed = false;

  Future<void> start() async {
    if (_closed || _watch != null) return;
    try {
      final directory = Directory(await bind.mainAgentWorkspaceDirectory());
      if (_closed) return;
      _watch = directory.watch().listen((event) {
        _notice(event is FileSystemMoveEvent ? event.destination ?? event.path : event.path);
      }, onError: (Object error) => _recover(error),
          onDone: () => _recover('工作区监听已结束'), cancelOnError: true);
      // Subscribe before listing so a request posted during startup is not missed.
      await for (final entry in directory.list(followLinks: false)) {
        if (_closed) return;
        _notice(entry.path);
      }
    } catch (error) {
      _recover(error);
    }
  }

  void _recover(Object error) {
    if (_closed || _retry != null) return;
    debugPrint('Agent 工作区监听：$error');
    _watch?.cancel();
    _watch = null;
    _retry = Timer(const Duration(seconds: 2), () {
      _retry = null;
      unawaited(start());
    });
  }

  void _notice(String path) {
    if (_closed || !path.endsWith('.work')) return;
    final id = p.basenameWithoutExtension(path);
    if (_handling.add(id)) unawaited(_handle(id));
  }

  Future<void> _handle(String id) async {
    try {
      final raw = await bind.mainAgentWorkspaceClaim(id: id, syncOnly: syncOnly);
      if (raw.isEmpty) return;
      Map<String, dynamic> result;
      try {
        if (_closed) throw StateError('当前工作区已关闭');
        final request = Map<String, dynamic>.from(jsonDecode(raw) as Map);
        if (request['action'] == 'send_file' && !syncOnly) {
          final entry = await QuickTransferManager.instance
              .sendAgentFile(request['peer'] as String, request['source'] as String, id);
          result = {'entry_id': entry};
        } else {
          result = agentSyncResult(folders, request);
        }
      } catch (error) {
        result = {'error': error.toString()};
      }
      await bind.mainAgentWorkspaceFinish(id: id, result: jsonEncode(result));
    } catch (error) {
      debugPrint('Agent 工作区请求 $id：$error');
    } finally {
      _handling.remove(id);
    }
  }

  void dispose() {
    _closed = true;
    _retry?.cancel();
    _watch?.cancel();
  }
}

Map<String, dynamic> agentSyncResult(FolderSyncModel model, Map<String, dynamic> request) {
  final id = request['folder_id'] as String;
  final folder = model.folders.where((f) => f.id == id).firstOrNull;
  if (!model.loaded || folder == null) throw StateError('当前用户没有这个同步目录');
  final trigger = request['action'] == 'sync_now';
  if (trigger && (request['revision'] != folder.revision || !model.syncNow(id))) {
    throw StateError('当前目录已变化、已暂停或调度器正交接');
  }
  if (!trigger && request['action'] != 'sync_status') throw StateError('未知的同步请求');
  final state = model.folderStatus(id);
  return {'folder_id': id, 'name': folder.name, 'revision': folder.revision,
    'mode': folder.mode, 'paused': folder.paused, 'busy': state.busy,
    'last_completed_ms': state.completed?.millisecondsSinceEpoch, 'failed': state.failed,
    'sent': state.sent, 'received': state.received, 'deleted': state.deleted,
    'conflicts': state.conflicts, 'held': state.held, 'scheduled': trigger,
    'waiting_for_update': model.waitingForUpdate, 'pending_definitions': model.pendingDefinitions(id)};
}
