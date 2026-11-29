import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/foundation.dart';
import 'package:get/get.dart';
import 'package:path/path.dart' as path;
import 'file_model.dart';
import '../common.dart' show readableFileSize;
import 'workspace_file_dialogs.dart';
import 'model.dart';
import 'platform_model.dart';
import '../generated_bridge.dart';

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
  QuickTransferItem(this.peer, this.name, this.id, this.folder);
}

/// Native Explorer/Finder drops use the existing authenticated file-transfer session.
/// The receiver resolves the inbox marker using its own settings.
class QuickTransferManager extends ChangeNotifier {
  QuickTransferManager._();
  static final instance = QuickTransferManager._();
  final Map<String, _QuickSendSession> _sessions = {};
  final _items = <QuickTransferItem>[];
  ValueChanged<String>? onTransferEnded;
  List<QuickTransferItem> get items => List.unmodifiable(_items);
  // Includes paths still being inspected before their transfer rows are created.
  bool get hasSessions => _sessions.isNotEmpty;
  Future<void> shutdown() async {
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

  Future<void> sendPaths(String peer, List<String> paths) async {
    if (peer.isEmpty || paths.isEmpty) return;
    final session =
        _sessions.putIfAbsent(peer, () => _QuickSendSession(peer, this));
    await session.enqueue(paths);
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

  Future<void> sendText(String peer, String text) async {
    if (peer.isEmpty || text.isEmpty) return;
    final reply = jsonDecode(await bind.mainGetCommon(
        key: 'lan-chat-send:${jsonEncode({'peer': peer, 'text': text})}')) as Map;
    if (reply['error'] != null) throw StateError(reply['error'].toString());
    if (reply['available'] == true) return;
    // Off-LAN conversations retain their authenticated session path. Discovery alone
    // cannot fall through into a file-transfer login or request remote approval.
    if (!await bind.mainPeerHasPassword(id: peer)) {
      throw StateError('此主机不在当前局域网，远程操作需要先验证连接码和密码');
    }
    final session =
        _sessions.putIfAbsent(peer, () => _QuickSendSession(peer, this));
    session.sendText(text);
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
  _PendingDrop(this.path, this.item, this.size);
}

/// Messages share the authenticated connection, but a file's final receipt
/// (or an indefinite user pause) must never hold up a chat message.
class QuickTransferChatQueue {
  final Future<void> Function(String) send;
  final void Function(String id, String status) record;
  final _pending = Queue<(String, String)>();
  bool _sending = false;
  QuickTransferChatQueue({required this.send, required this.record});

  bool get busy => _sending || _pending.isNotEmpty;

  void add(String text, String id) => _pending.addLast((text, id));

  Future<void> flush() async {
    if (_sending) return;
    _sending = true;
    try {
      while (_pending.isNotEmpty) {
        final (text, id) = _pending.removeFirst();
        var status = kConvStatusSent;
        try {
          await send(text);
        } catch (_) {
          status = kConvStatusFailed;
        }
        record(id, status);
      }
    } finally {
      _sending = false;
    }
  }

  void failPending() {
    while (_pending.isNotEmpty) {
      record(_pending.removeFirst().$2, kConvStatusFailed);
    }
  }
}

class _QuickSendSession {
  final String peer;
  final QuickTransferManager owner;
  late final FFI _ffi;
  final Map<int, _PendingDrop> _jobs = {};
  final List<_PendingDrop> _queue = [];
  late final _chat = QuickTransferChatQueue(
      send: (text) => bind.sessionSendChat(sessionId: _ffi.sessionId, text: text),
      record: (id, status) {
        bind.mainConversationSetStatus(peer: peer, entryId: id, status: status);
      });
  bool _started = false, _ready = false, _flushing = false, _closed = false;
  Timer? _idle, _deadline, _watchdog;
  DateTime _lastProgress = DateTime.now();
  int _lastBytes = -1;
  int _enqueuing = 0;
  _PendingDrop? _preparing;
  Worker? _readyWorker;
  StreamSubscription<List<JobProgress>>? _jobSubscription;
  _QuickSendSession(this.peer, this.owner);

  String _history(String kind, String name, int size, {String text = ''}) =>
      bind
          .mainConversationAppend(
              peer: peer,
              entry: ConversationEntry(
                  id: '',
                  ts: 0,
                  dir: 'out',
                  kind: kind,
                  text: text,
                  items: name.isEmpty ? [] : [name],
                  size: size,
                  status: kConvStatusSending))
          .id;

  Future<void> enqueue(List<String> paths) async {
    _idle?.cancel();
    _enqueuing++;
    try {
      for (final input in paths) {
        final local = path.normalize(input);
        final stat = await FileStat.stat(local);
        if (_closed) throw StateError('文件连接已关闭，请重新拖入');
        final folder = stat.type == FileSystemEntityType.directory;
        final item = QuickTransferItem(
            peer,
            path.basename(local),
            _history(folder ? 'folder' : 'file', path.basename(local),
                folder || stat.size < 0 ? 0 : stat.size),
            folder)
          ..totalBytes = !folder && stat.size >= 0 ? stat.size : null;
        owner._add(item);
        if (stat.type != FileSystemEntityType.file && !folder) {
          _finish(item, '文件不存在、无法访问或不支持此类型',
              conversation: kConvStatusFailed);
          continue;
        }
        _queue.add(_PendingDrop(local, item, folder ? 0 : stat.size));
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
  }

  void sendText(String text) {
    _idle?.cancel();
    _chat.add(text, _history('text', '', 0, text: text));
    _start();
    _flushChat();
  }

  Future<void> _flushChat() async {
    if (!_ready || _closed) return;
    try {
      await _chat.flush();
    } finally {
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
        _flushChat();
        _flush();
      }
    });
    _jobSubscription = _ffi.fileModel.jobController.jobTable.listen(_onJobs);
    _ffi.fileTaskMessage = WorkspaceFileDialogs(_ffi, peer, _failAll).handle;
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
      while (!_closed) {
        final index = _queue.indexWhere((drop) => !drop.item.paused);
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
          _jobs[jobId] = drop;
          _lastProgress = DateTime.now();
          await bind.sessionSendFiles(
              sessionId: _ffi.sessionId,
              actId: jobId,
              path: drop.path,
              to: '$kQuickInbox/${drop.item.name}',
              fileNum: 0,
              includeHidden: true,
              isRemote: false,
              isDir: drop.item.folder);
          // The user may have paused while the job was still being prepared.
          if (drop.item.paused && !drop.item.done) {
            bind.sessionPauseJob(sessionId: _ffi.sessionId, actId: jobId);
          }
          await drop.finished.future;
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
    }
    owner.changed();
    _scheduleClose();
  }

  void _finish(QuickTransferItem item, String status,
      {String conversation = kConvStatusSent}) {
    if (item.done) return;
    item
      ..done = true
      ..failed = conversation == kConvStatusFailed
      ..status = status;
    final saved = bind.mainConversationSetStatus(
        peer: peer, entryId: item.id, status: conversation);
    if (!saved) debugPrint('Could not persist the attachment transfer result');
    owner.changed();
    owner.onTransferEnded?.call(peer);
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
    _chat.failPending();
    _queue.clear();
    _jobs.clear();
    return _teardown();
  }

  void _scheduleClose() {
    if (_closed ||
        _enqueuing > 0 ||
        _flushing ||
        _queue.isNotEmpty ||
        _chat.busy ||
        _jobs.isNotEmpty) return;
    _idle?.cancel();
    _idle = Timer(const Duration(seconds: 8), _teardown);
  }

  Future<void> _teardown() async {
    if (_closed) return;
    _closed = true;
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
