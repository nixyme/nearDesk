import 'dart:async';
import 'dart:io';

import 'package:get/get.dart';

import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import '../generated_bridge.dart';

/// The inbox marker, resolved by the receiving side (Rust, `connection.rs`): a quick transfer
/// addresses `:quick-inbox/<top-level name>` — the same destination shape a file-manager send
/// has, with the marker standing in for the directory.
const String kQuickInbox = ':quick-inbox';

/// Statuses as the history store knows them (mirror of `src/conversation.rs`).
const String kConvStatusSending = 'sending';
const String kConvStatusSent = 'sent';
const String kConvStatusFailed = 'failed';
const String kConvStatusInterrupted = 'interrupted';

/// Headless drop-to-send: the DragTo interaction, on nearDesk's own session machinery.
///
/// One hidden file-transfer [`FFI`] per peer, created on first drop and torn down shortly
/// after the last job settles. Everything reuses the real session path — authentication,
/// transport racing (nearlink first), the 128 KiB block protocol, the server-side inbox and
/// collision-dedup — so "quick" adds no protocol of its own, only the absence of a window.
///
/// Progress does not live in the history (it is ephemeral and the conversation window can
/// read `jobTable` directly); the history only receives the terminal states.
class QuickTransferManager {
  QuickTransferManager._();

  static final QuickTransferManager instance = QuickTransferManager._();

  final Map<String, _QuickSendSession> _sessions = {};

  /// Sends files/folders to [peer], writing one history entry per item first, then driving
  /// them over the (possibly new) hidden session.
  Future<void> sendPaths(String peer, List<String> paths) async {
    if (peer.isEmpty || paths.isEmpty) return;
    final session = _sessions[peer] ?? _newSession(peer);
    await session.enqueue(paths);
  }

  /// Sends one line of text over the same hidden session (Misc.chat_message; the server
  /// dispatches it generically and records the receiving side's history itself).
  Future<void> sendText(String peer, String text) async {
    if (peer.isEmpty || text.isEmpty) return;
    final session = _sessions[peer] ?? _newSession(peer);
    await session.sendText(text);
  }

  _QuickSendSession _newSession(String peer) {
    final s = _QuickSendSession(peer);
    _sessions[peer] = s;
    return s;
  }

  void _remove(String peer) {
    _sessions.remove(peer);
  }
}

class _PendingDrop {
  final String path;
  final String historyId;
  final bool isDir;
  _PendingDrop(this.path, this.historyId, this.isDir);
}

class _QuickSendSession {
  final String peer;
  late final FFI _ffi;
  final Map<int, String> _jobToHistory = {};
  final List<_PendingDrop> _queue = [];
  final List<(String, String)> _textQueue = []; // (text, history id)
  bool _started = false;
  bool _sent = false;
  Timer? _idleClose;
  Timer? _connectDeadline;
  Worker? _readyWorker;
  int _nextJobId = 1;

  _QuickSendSession(this.peer);

  Future<void> sendText(String text) async {
    _idleClose?.cancel();
    _startIfNeeded();
    final rec = bind.mainConversationAppend(
        peer: peer,
        entry: ConversationEntry(
          id: '',
          ts: 0,
          dir: 'out',
          kind: 'text',
          text: text,
          items: [],
          size: 0,
          status: kConvStatusSending,
        ));
    if (!_sent) {
      _textQueue.add((text, rec.id));
    } else {
      await _doSendText(text, rec.id);
    }
    _armConnectDeadline();
  }

  Future<void> _doSendText(String text, String historyId) async {
    await bind.sessionSendChat(sessionId: _ffi.sessionId, text: text);
    bind.mainConversationSetStatus(
        peer: peer, entryId: historyId, status: kConvStatusSent);
  }

  Future<void> enqueue(List<String> paths) async {
    _idleClose?.cancel();
    _startIfNeeded();
    for (final p in paths) {
      final f = File(p);
      final d = Directory(p);
      final isDir = !f.existsSync() && d.existsSync();
      if (!isDir && !f.existsSync()) continue;
      final size = isDir ? 0 : f.lengthSync();
      final name = p.split(Platform.pathSeparator).last;
      final rec = bind.mainConversationAppend(
          peer: peer,
          entry: ConversationEntry(
            id: '',
            ts: 0,
            dir: 'out',
            kind: isDir ? 'folder' : 'file',
            text: '',
            items: [name],
            size: size,
            status: kConvStatusSending,
          ));
      _queue.add(_PendingDrop(p, rec.id, isDir));
    }
    _flushIfReady();
    _armConnectDeadline();
  }

  void _startIfNeeded() {
    if (_started) return;
    _started = true;
    _ffi = FFI(null);
    Get.put<FFI>(_ffi, tag: 'quick_$peer');
    _ffi.start(peer, isFileTransfer: true);
    // The session is ready to carry files once peer_info has arrived; jobTable then carries
    // every job's terminal state back to the history.
    _readyWorker = ever(_ffi.ffiModel.pi.isSet, (v) {
      if (v == true) {
        _sent = true;
        _connectDeadline?.cancel();
        _flushIfReady();
      }
    });
    _ffi.fileModel.jobController.jobTable.listen(_onJobs);
  }

  void _flushIfReady() {
    if (!_sent) return;
    final texts = List<(String, String)>.from(_textQueue);
    _textQueue.clear();
    for (final (text, historyId) in texts) {
      _doSendText(text, historyId);
    }
    if (_queue.isEmpty) return;
    final drops = List<_PendingDrop>.from(_queue);
    _queue.clear();
    for (final d in drops) {
      final name = d.path.split(Platform.pathSeparator).last;
      final jobId = _nextJobId++;
      _jobToHistory[jobId] = d.historyId;
      bind.sessionSendFiles(
        sessionId: _ffi.sessionId,
        actId: jobId,
        path: d.path,
        to: '$kQuickInbox/$name',
        fileNum: 0,
        includeHidden: true,
        isRemote: false,
        isDir: d.isDir,
      );
    }
  }

  void _onJobs(List<JobProgress> jobs) {
    if (jobs.isEmpty && _sent && _queue.isEmpty) {
      _scheduleIdleClose();
      return;
    }
    var active = false;
    for (final job in jobs) {
      final historyId = _jobToHistory[job.id];
      if (historyId == null) continue;
      switch (job.state) {
        case JobState.done:
          bind.mainConversationSetStatus(
              peer: peer, entryId: historyId, status: kConvStatusSent);
          _jobToHistory.remove(job.id);
          break;
        case JobState.error:
          bind.mainConversationSetStatus(
              peer: peer, entryId: historyId, status: kConvStatusFailed);
          _jobToHistory.remove(job.id);
          break;
        case JobState.inProgress:
        case JobState.paused:
        case JobState.none:
          active = true;
          break;
      }
    }
    if (!active && _queue.isEmpty && _jobToHistory.isEmpty) {
      _scheduleIdleClose();
    }
  }

  /// If the session never becomes ready (wrong password, peer offline), the entries the user
  /// saw appear as "sending" must not stay that way forever.
  void _armConnectDeadline() {
    _connectDeadline?.cancel();
    _connectDeadline = Timer(const Duration(seconds: 45), () {
      if (!_sent) {
        for (final d in _queue) {
          bind.mainConversationSetStatus(
              peer: peer, entryId: d.historyId, status: kConvStatusFailed);
        }
        _queue.clear();
        _scheduleIdleClose();
      }
    });
  }

  void _scheduleIdleClose() {
    _idleClose?.cancel();
    _idleClose = Timer(const Duration(seconds: 8), _teardown);
  }

  Future<void> _teardown() async {
    _readyWorker?.dispose();
    _readyWorker = null;
    _connectDeadline?.cancel();
    _idleClose?.cancel();
    QuickTransferManager.instance._remove(peer);
    try {
      _ffi.close();
      Get.delete<FFI>(tag: 'quick_$peer');
    } catch (e) {
      debugPrint('QuickTransfer teardown for $peer: $e');
    }
  }
}

void debugPrint(String s) => print('[QuickTransfer] $s');
