import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/foundation.dart';
import 'package:get/get.dart';
import 'package:path/path.dart' as path;
import 'file_model.dart';
import 'connection_path.dart';
import 'conversation_outbox.dart';
import '../common.dart' show readableFileSize;
import 'workspace_file_dialogs.dart';
import 'model.dart';
import 'platform_model.dart';
import '../generated_bridge.dart' if (dart.library.html) '../web/bridge.dart';

const String kQuickInbox = ':quick-inbox';
const String kConvStatusSending = 'sending';
const String kConvStatusSent = 'sent';
const String kConvStatusFailed = 'failed';
const String kConvStatusInterrupted = 'interrupted';
const String kConvStatusCanceled = 'canceled';

class QuickTransferItem {
  final String peer, name, id;
  final bool folder;
  String status = '等待连接';
  String? averageLabel;
  int finishedBytes = 0;
  int? totalBytes;
  bool done = false, failed = false;
  /// Set while the user holds this transfer: the Rust sender stops between blocks and the
  /// open file cursor and the peer's write job stay in place, so resuming continues in place.
  bool paused = false;
  /// Set when the user cancels: the item keeps its "已取消" result even if a late job event
  /// still arrives for the job being torn down.
  bool canceled = false;
  /// The Rust transfer job backing this item once it leaves the queue.
  int? jobId;
  ConnectionPath? connectionPath;
  String? _imageDraft;
  QuickTransferItem(this.peer, this.name, this.id, this.folder);
}

/// Native Explorer/Finder drops use the existing authenticated file-transfer session.
/// The receiver resolves the inbox marker using its own settings.
class QuickTransferManager extends ChangeNotifier {
  QuickTransferManager._();
  static final instance = QuickTransferManager._();
  final Map<String, _QuickSendSession> _sessions = {};
  final _items = <QuickTransferItem>[];
  ValueChanged<String>? onTransferChanged;
  List<QuickTransferItem> get items => List.unmodifiable(_items);
  // Includes paths still being inspected before their transfer rows are created.
  bool get hasSessions => _sessions.isNotEmpty;
  late final outbox = ConversationOutbox(
      pending: (peer) => bind.mainConversationPendingIds(peer: peer),
      deliver: _deliver,
      onError: (error) => debugPrint('文字消息仍在待发队列：$error'));

  Future<void> shutdown() async {
    outbox.dispose();
    await Future.wait(
        _sessions.values.toList().map((session) => session._failAll('应用已退出')));
  }
  void changed() => notifyListeners();
  void _add(QuickTransferItem item) {
    _items.insert(0, item);
    while (_items.length > 100 && _items.last.done) {
      _items.removeLast();
    }
    changed();
  }

  Future<void> sendPaths(String peer, List<String> paths, {bool imageDraft = false}) async {
    if (peer.isEmpty || paths.isEmpty) return;
    final session =
        _sessions.putIfAbsent(peer, () => _QuickSendSession(peer, this));
    await session.enqueue(paths, imageDraft: imageDraft);
  }

  Future<String> sendAgentFile(String peer, String path, String operationId) async {
    if (!await bind.mainPeerHasPassword(id: peer)) {
      throw StateError('请先验证此联系人的文件会话');
    }
    final session = _sessions.putIfAbsent(peer, () => _QuickSendSession(peer, this));
    final id = await session.enqueue([path], agentOperation: operationId);
    if (id == null) throw StateError('文件未进入发送队列');
    return id;
  }

  /// Pauses an active send or resumes a paused one; queued items pause before they start.
  void togglePause(QuickTransferItem item) {
    if (item.done) return;
    _sessions[item.peer]?.togglePause(item);
  }

  /// Cancels a queued or running send. A running job is torn down on both sides through the
  /// existing transfer-cancel message, so the peer also removes its partial file.
  void cancel(QuickTransferItem item) {
    if (item.done) return;
    _sessions[item.peer]?.cancel(item);
  }

  /// Applies one of the conversation window's transfer actions. Returns false when the item
  /// no longer exists (its owner window may have closed or the send already finished).
  bool control(String action, String peer, String entry) {
    QuickTransferItem? item;
    for (final candidate in _items) {
      if (candidate.peer == peer && candidate.id == entry) {
        item = candidate;
        break;
      }
    }
    if (item == null || item.done) return false;
    final session = _sessions[peer];
    if (session == null) return false;
    if (action == 'pause-transfer') {
      if (!item.paused) session.togglePause(item);
    } else if (action == 'resume-transfer') {
      if (item.paused) session.togglePause(item);
    } else if (action == 'cancel-transfer') {
      session.cancel(item);
    } else {
      return false;
    }
    return true;
  }

  Future<void> sendText(String peer, String text, {bool markdown = false}) async {
    await bind.mainConversationQueueText(peer: peer, text: text, markdown: markdown);
    unawaited(outbox.wake(peer));
  }

  Future<void> _deliver(String peer, String id) async {
    try {
      if (await bind.mainConversationDeliverLan(peer: peer, entryId: id)) return;
    } catch (_) {
      // An old discovery address may still look local after the peer moves.
      // An authenticated session can safely retry the same journal id.
      if (!await bind.mainPeerHasPassword(id: peer)) rethrow;
    }
    if (!await bind.mainPeerHasPassword(id: peer)) {
      throw StateError('等待局域网联系人上线');
    }
    final session =
        _sessions.putIfAbsent(peer, () => _QuickSendSession(peer, this));
    await session.deliverChat(id);
  }

  void _remove(_QuickSendSession session) {
    if (identical(_sessions[session.peer], session)) {
      _sessions.remove(session.peer);
    }
  }
}

class _PendingDrop {
  final String path;
  final QuickTransferItem item;
  final int size;
  final finished = Completer<void>();
  final String? agentOperation;
  _PendingDrop(this.path, this.item, this.size, this.agentOperation);
}

class _QuickSendSession {
  final String peer;
  final QuickTransferManager owner;
  late final FFI _ffi;
  final Map<int, _PendingDrop> _jobs = {};
  final List<_PendingDrop> _queue = [];
  final _connected = Completer<bool>();
  int _chatUsers = 0;
  bool _authenticationRequired = false;
  bool _started = false, _ready = false, _flushing = false, _closed = false;
  Timer? _idle, _deadline, _watchdog;
  DateTime _lastProgress = DateTime.now();
  int _lastBytes = -1;
  int _enqueuing = 0;
  _PendingDrop? _preparing;
  Worker? _readyWorker;
  StreamSubscription<List<JobProgress>>? _jobSubscription;
  _QuickSendSession(this.peer, this.owner);

  Future<String> _history(String kind, String name, int size, {String text = '', String id = ''}) async {
    final entry = await bind
          .mainConversationAppend(
              peer: peer,
              entry: ConversationEntry(
                  id: id,
                  ts: 0,
                  dir: 'out',
                  kind: kind,
                  text: text,
                  items: name.isEmpty ? [] : [name],
                  size: size,
                  status: kConvStatusSending));
    if (entry.id.isEmpty) throw StateError('无法保存待发送记录');
    return entry.id;
  }

  Future<String?> enqueue(List<String> paths, {bool imageDraft = false, String? agentOperation}) async {
    _idle?.cancel();
    _enqueuing++;
    String? entryId;
    try {
      for (final input in paths) {
        final local = path.normalize(input);
        final stat = await FileStat.stat(local);
        if (_closed) throw StateError('文件连接已关闭，请重新拖入');
        final folder = stat.type == FileSystemEntityType.directory;
        final item = QuickTransferItem(
            peer,
            path.basename(local),
            await _history(folder ? 'folder' : imageDraft && path.basename(local).startsWith('截图-')
                ? 'screenshot' : 'file', path.basename(local),
                folder || stat.size < 0 ? 0 : stat.size, id: agentOperation ?? ''),
            folder)
          ..totalBytes = !folder && stat.size >= 0 ? stat.size : null;
        if (imageDraft) item._imageDraft = local;
        owner._add(item);
        entryId = item.id;
        if (_closed) {
          _finish(item, '文件连接已关闭', conversation: kConvStatusFailed);
          break;
        }
        if (stat.type != FileSystemEntityType.file && !folder) {
          _finish(item, '文件不存在、无法访问或不支持此类型',
              conversation: kConvStatusFailed);
          continue;
        }
        if (!folder && const {'.png', '.jpg', '.jpeg', '.gif', '.webp'}
            .contains(path.extension(local).toLowerCase())) {
          try {
            await bind.mainConversationThumbnail(peer: peer, entryId: item.id, outgoingPath: local);
          } catch (error) {
            debugPrint('无法生成图片缩略图：$error');
          }
          if (item.done || _closed) {
            _finish(item, '传输已中断', conversation: kConvStatusInterrupted);
            continue;
          }
        }
        _queue.add(_PendingDrop(local, item, folder ? 0 : stat.size, agentOperation));
      }
    } finally {
      _enqueuing--;
      if (!_closed && _queue.isNotEmpty) {
        _start();
        _flush();
      } else if (!_started && _enqueuing == 0) {
        owner._remove(this);
      } else {
        _scheduleClose();
      }
    }
    return entryId;
  }

  Future<void> deliverChat(String id) async {
    _idle?.cancel();
    _chatUsers++;
    try {
      _start();
      if (!await _connected.future || _closed) {
        if (_authenticationRequired) throw ConversationVerificationRequired();
        throw StateError('等待联系人上线');
      }
      await bind.sessionDeliverChat(sessionId: _ffi.sessionId, peer: peer, entryId: id);
    } finally {
      _chatUsers--;
      _scheduleClose();
    }
  }

  /// Holds or releases this item. A queued item is simply skipped until it is resumed; a running
  /// Rust job stops between blocks and continues from the same file offset when released.
  void togglePause(QuickTransferItem item) {
    if (item.done) return;
    if (item.paused) {
      item
        ..paused = false
        ..status = '发送中';
      final jobId = item.jobId;
      if (jobId != null) {
        bind.sessionResumeJob(
            sessionId: _ffi.sessionId, actId: jobId, isRemote: false);
      }
      // The pause may itself have exceeded the stall watchdog's window.
      _lastProgress = DateTime.now();
      _flush();
    } else {
      item
        ..paused = true
        ..status = '传输已暂停';
      final jobId = item.jobId;
      if (jobId != null) {
        bind.sessionPauseJob(sessionId: _ffi.sessionId, actId: jobId);
      }
    }
    owner.changed();
  }

  /// Cancels this item and, for a running job, tells the peer to drop its partial file too.
  void cancel(QuickTransferItem item) {
    if (item.done) return;
    item
      ..canceled = true
      ..paused = false;
    _queue.removeWhere((drop) => identical(drop.item, item));
    final jobId = item.jobId;
    if (jobId != null) {
      final drop = _jobs.remove(jobId);
      _ffi.fileModel.jobController.jobTable
          .removeWhere((job) => job.id == jobId);
      bind.sessionCancelJob(sessionId: _ffi.sessionId, actId: jobId);
      if (drop != null && !drop.finished.isCompleted) drop.finished.complete();
    }
    final preparing = _preparing;
    if (preparing != null &&
        identical(preparing.item, item) &&
        !preparing.finished.isCompleted) {
      preparing.finished.complete();
    }
    _finish(item, '已取消', conversation: kConvStatusCanceled);
    unawaited(_flush());
    _scheduleClose();
  }

  void _start() {
    if (_started) return;
    _started = true;
    _ffi = FFI(null);
    Get.put<FFI>(_ffi, tag: 'quick_${_ffi.sessionId}');
    _readyWorker = ever(_ffi.ffiModel.pi.isSet, (ready) {
      if (ready == true && !_closed) {
        _ready = true;
        _deadline?.cancel();
        if (!_connected.isCompleted) _connected.complete(true);
        _flush();
      }
    });
    _jobSubscription = _ffi.fileModel.jobController.jobTable.listen(_onJobs);
    final dialogs = WorkspaceFileDialogs(_ffi, peer, _failAll);
    _ffi.fileTaskMessage = (event) {
      if (_chatUsers > 0 && _queue.isEmpty && _jobs.isEmpty && _enqueuing == 0 &&
          const {'input-password', 're-input-password', 'input-2fa', 'wait-remote-accept-nook'}
              .contains(event['type'])) {
        _authenticationRequired = true;
        unawaited(_failAll('联系人连接需要重新验证'));
        return true;
      }
      return dialogs.handle(event);
    };
    _ffi.start(peer, isFileTransfer: true);
    _deadline = Timer(const Duration(seconds: 45), () {
      if (!_ready) _failAll('连接超时，请确认对方在线并允许文件访问');
    });
    _watchdog = Timer.periodic(const Duration(seconds: 15), (_) {
      // A user-held transfer is expected to make no progress; only a running one can stall.
      if (_jobs.values.any((drop) => !drop.item.paused) &&
          DateTime.now().difference(_lastProgress) >
              const Duration(minutes: 5)) {
        _failAll('传输长时间无进展，请检查连接后重新发送');
      }
    });
  }

  Future<void> _flush() async {
    if (!_ready || _flushing || _closed) return;
    _flushing = true;
    try {
      while (!_closed && _jobs.length < 3) {
        final activeNames = _jobs.values.map((drop) => drop.item.name.toLowerCase()).toSet();
        final index = _queue.indexWhere((drop) =>
            !drop.item.paused && !activeNames.contains(drop.item.name.toLowerCase()));
        if (index < 0) break;
        final drop = _queue.removeAt(index);
        _preparing = drop;
        try {
          drop.item.status = '准备发送';
          owner.changed();
          if (drop.item.folder) {
            // Materialize directories as well, including a completely empty dropped folder.
            final reply = await bind.sessionGetCommon(
                sessionId: _ffi.sessionId,
                key: 'workspace-sync',
                param: jsonEncode({
                  'operation': 'inbox_directories',
                  'local_root': drop.path
                }));
            if (reply == null || reply.isEmpty) {
              throw StateError('对方未支持文件夹拖放，请更新双方 NearDesk');
            }
            final result = jsonDecode(reply) as Map;
            if (result['error'] != null) throw StateError(result['error']);
          }
          if (_closed || drop.item.done) {
            if (!drop.item.done) {
              _finish(drop.item, '传输已中断', conversation: kConvStatusFailed);
            }
            if (!drop.finished.isCompleted) drop.finished.complete();
            continue;
          }
          final entry = Entry()
            ..path = drop.path
            ..name = drop.item.name
            ..size = drop.size
            ..entryType = drop.item.folder ? 0 : 4;
          final jobId =
              _ffi.fileModel.jobController.addTransferJob(entry, false);
          drop.item.jobId = jobId;
          drop.item.connectionPath = _ffi.qualityMonitorModel.data.path;
          _jobs[jobId] = drop;
          _lastProgress = DateTime.now();
          if (drop.agentOperation != null) {
            await bind.sessionSendAgentFile(sessionId: _ffi.sessionId, jobId: jobId,
                operationId: drop.agentOperation!);
          } else {
            await bind.sessionSendFiles(
              sessionId: _ffi.sessionId,
              actId: jobId,
              path: drop.path,
              to: '$kQuickInbox/${drop.item.name}',
              fileNum: 0,
              includeHidden: true,
              isRemote: false,
              isDir: drop.item.folder);
          }
          // The user may have paused while the job was still being prepared.
          if (drop.item.paused && !drop.item.done) {
            bind.sessionPauseJob(sessionId: _ffi.sessionId, actId: jobId);
          }
        } catch (e) {
          _jobs.removeWhere((_, pending) => identical(pending, drop));
          _finish(drop.item, '发送失败：$e', conversation: kConvStatusFailed);
        } finally {
          _preparing = null;
        }
      }
    } finally {
      _flushing = false;
      _scheduleClose();
    }
  }

  void _onJobs(List<JobProgress> jobs) {
    var bytes = 0;
    for (final job in jobs) {
      bytes += job.finishedSize;
      final drop = _jobs[job.id];
      if (drop == null) continue;
      drop.item.finishedBytes = job.finishedSize;
      if (job.totalSize > 0) drop.item.totalBytes = job.totalSize;
      if (job.state == JobState.done || job.state == JobState.error) {
        final failed = job.state == JobState.error || job.err.isNotEmpty;
        drop.item.averageLabel = failed ? null : job.averageLabel;
        final sent = ['已发送到对方接收目录', if (job.averageLabel != null) job.averageLabel!].join(' · ');
        _finish(drop.item, failed ? '发送失败：${job.err}' : sent,
            conversation: failed ? kConvStatusFailed : kConvStatusSent);
        _jobs.remove(job.id);
        if (!drop.finished.isCompleted) drop.finished.complete();
      } else if (drop.item.paused) {
        drop.item.status = '传输已暂停';
      } else {
        drop.item.status =
            job.state == JobState.paused ? '传输已暂停' :
                '${job.totalSize > 0 && job.finishedSize >= job.totalSize ? "等待对方完成接收" : "发送中"} · ${readableFileSize(job.speed)}/s';
      }
    }
    if (_lastBytes != bytes) {
      _lastBytes = bytes;
      _lastProgress = DateTime.now();
      owner.onTransferChanged?.call(peer);
    }
    owner.changed();
    if (_queue.isNotEmpty && _jobs.length < 3) unawaited(_flush());
    _scheduleClose();
  }

  void _finish(QuickTransferItem item, String status,
      {String conversation = kConvStatusSent}) {
    if (item.done) return;
    final draft = item._imageDraft;
    if (draft != null) {
      unawaited(bind.mainConversationDiscardImage(path: draft)
          .catchError((Object error) => debugPrint('无法移除图片草稿：$error')));
    }
    item
      ..done = true
      ..failed = conversation == kConvStatusFailed
      ..status = status;
    owner.changed();
    bind.mainConversationSetStatus(peer: peer, entryId: item.id, status: conversation)
        .then((saved) {
          if (!saved) debugPrint('Could not persist the attachment transfer result');
          owner.onTransferChanged?.call(peer);
        });
  }

  Future<void> _failAll(String error) {
    for (final drop in [
      ..._queue,
      ..._jobs.values,
      if (_preparing != null) _preparing!
    ]) {
      _finish(drop.item, error, conversation: kConvStatusFailed);
      if (!drop.finished.isCompleted) drop.finished.complete();
    }
    _queue.clear();
    _jobs.clear();
    return _teardown();
  }

  void _scheduleClose() {
    if (_closed ||
        _enqueuing > 0 ||
        _flushing ||
        _queue.isNotEmpty ||
        _chatUsers > 0 ||
        _jobs.isNotEmpty) return;
    _idle?.cancel();
    _idle = Timer(const Duration(seconds: 8), _teardown);
  }

  Future<void> _teardown() async {
    if (_closed) return;
    _closed = true;
    if (!_connected.isCompleted) _connected.complete(false);
    owner._remove(this);
    _readyWorker?.dispose();
    _deadline?.cancel();
    _idle?.cancel();
    _watchdog?.cancel();
    await _jobSubscription?.cancel();
    if (_started) {
      _ffi.dialogManager.dismissAll();
      await _ffi.fileModel.close();
      await _ffi.close();
      await Get.delete<FFI>(tag: 'quick_${_ffi.sessionId}');
    }
  }
}
