import 'dart:async';

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/foundation.dart';
import 'package:path/path.dart' as path;

import 'connection_path.dart';
import 'file_model.dart' show JobProgress, JobState, JobType;

const sessionUpdate = 'workspace-session-update';
const sessionAction = 'workspace-session-action';

enum SessionPhase { connecting, verifying, connected, retrying, interrupted }

enum SessionKind { desktop, files, sync, terminal, camera, tunnel, rdp, ssh }

class WorkspaceConnection {
  final int window;
  final String id, peer;
  final SessionKind kind;
  final SessionPhase phase;
  final bool direct;
  final String streamType;
  final bool suggestIpv6;
  final LatencyComparison? comparison;
  final int? delay;
  final String transfer;
  final double? progress;

  const WorkspaceConnection(
      this.window, this.id, this.peer, this.kind, this.phase,
      {this.direct = false,
      this.streamType = '',
      this.suggestIpv6 = false,
      this.comparison,
      this.delay,
      this.transfer = '',
      this.progress});

  ConnectionPath? get path => connected && streamType.isNotEmpty
      ? ConnectionPath(streamType, direct: direct)
      : null;

  bool get connected => phase == SessionPhase.connected;
  bool get fileSession => kind == SessionKind.files || kind == SessionKind.sync;

  Future<bool> activate({bool close = false}) async {
    try {
      return await DesktopMultiWindow.invokeMethod(
              window, sessionAction, {'id': id, 'close': close}) ==
          true;
    } catch (e) {
      debugPrint('Connection window unavailable: $e');
      return false;
    }
  }
}

/// A session may move between windows. Its previous owner can only retire its
/// own entry. Desktop, file and terminal sessions for the same peer are distinct.
class WorkspaceConnections extends ChangeNotifier {
  static final instance = WorkspaceConnections();
  final _sessions = <(int, String), WorkspaceConnection>{};
  Iterable<WorkspaceConnection> get sessions => _sessions.values;

  // Authenticated sync rounds run in the main window, without a tab to activate.
  Future<T> trackFolderSync<T>(String id, String peer, Future<T> Function() run,
      {ConnectionPath? path}) async {
    final key = (0, id);
    _sessions[key] = WorkspaceConnection(
        0, id, peer, SessionKind.sync, SessionPhase.connected,
        direct: path?.direct == true, streamType: path?.streamType ?? '');
    notifyListeners();
    try {
      return await run();
    } finally {
      _sessions.remove(key);
      notifyListeners();
    }
  }

  void update(int window, Map data) {
    if (window <= 0 || data['id'] is! String) return;
    final id = data['id'] as String;
    final key = (window, id);
    if (data['closed'] == true) {
      if (_sessions.remove(key) == null) return;
    } else {
      _sessions[key] = WorkspaceConnection(
          window,
          id,
          data['peer'] as String,
          SessionKind.values.byName(data['kind']),
          SessionPhase.values.byName(data['phase']),
          direct: data['direct'] == true,
          streamType: data['streamType'] as String? ?? '',
          suggestIpv6: data['suggestIpv6'] == true,
          comparison: switch ((data['ipv4Ms'], data['ipv6Ms'])) {
            (int ipv4, int ipv6) => (ipv4: ipv4, ipv6: ipv6),
            _ => null,
          },
          delay: data['delay'] as int?,
          transfer: data['transfer'] ?? '',
          progress: (data['progress'] as num?)?.toDouble());
    }
    notifyListeners();
  }

  void removeWindow(int window) {
    final previous = _sessions.length;
    _sessions.removeWhere((key, _) => key.$1 == window);
    if (_sessions.length != previous) notifyListeners();
  }
}

/// Lives in the owning tab's isolate. Only sends changes from existing session
/// events, never connection secrets, full file paths or frame data.
class SessionReporter {
  static final _local = <String, SessionReporter>{};
  static SessionReporter? lookup(String id) => _local[id];
  final String id, peer;
  final SessionKind kind;
  final Future<void> Function(Map<String, dynamic>) _send;
  SessionPhase _phase = SessionPhase.connecting;
  bool _direct = false;
  String _streamType = '';
  bool _suggestIpv6 = false;
  LatencyComparison? _comparison;
  int? _delay;
  String _transfer = '';
  double? _progress;
  StreamSubscription<List<JobProgress>>? _jobs;
  final _sinceDelay = Stopwatch();

  SessionReporter(this.id, this.peer, this.kind,
      {Stream<List<JobProgress>>? jobs,
      Future<void> Function(Map<String, dynamic>)? send})
      : _send = send ?? _toMain {
    _local[id] = this;
    _publish();
    _jobs = jobs?.listen(_updateJobs);
  }

  static Future<void> _toMain(Map<String, dynamic> data) async {
    try {
      await DesktopMultiWindow.invokeMethod(0, sessionUpdate, data);
    } catch (e) {
      debugPrint('Could not update connection overview: $e');
    }
  }

  void _publish() {
    if (!identical(_local[id], this)) return;
    unawaited(_send({
      'id': id,
      'peer': peer,
      'kind': kind.name,
      'phase': _phase.name,
      'direct': _direct,
      if (_streamType.isNotEmpty) 'streamType': _streamType,
      if (_suggestIpv6) 'suggestIpv6': true,
      if (_comparison != null) 'ipv4Ms': _comparison!.ipv4,
      if (_comparison != null) 'ipv6Ms': _comparison!.ipv6,
      if (_delay != null) 'delay': _delay,
      if (_transfer.isNotEmpty) 'transfer': _transfer,
      if (_progress != null) 'progress': _progress
    }));
  }

  void phase(SessionPhase next, {bool direct = false, String streamType = ''}) {
    if (next == _phase && _direct == direct && _streamType == streamType) {
      return;
    }
    _phase = next;
    _direct = direct;
    _streamType = streamType;
    _suggestIpv6 = false;
    _comparison = null;
    _delay = null;
    _sinceDelay.stop();
    _publish();
  }

  void pathChanged(String streamType) {
    if (_phase == SessionPhase.connected) {
      phase(_phase, direct: _direct, streamType: streamType);
    }
  }

  void ended() {
    if (_phase == SessionPhase.connected) phase(SessionPhase.interrupted);
  }

  void latency(String? value,
      {bool suggestIpv6 = false, LatencyComparison? comparison}) {
    if (_phase != SessionPhase.connected) return;
    final delay = int.tryParse(value ?? '');
    final adviceChanged = _suggestIpv6 != suggestIpv6 ||
        (_comparison == null) != (comparison == null);
    final due =
        !_sinceDelay.isRunning || _sinceDelay.elapsedMilliseconds >= 3000;
    if (delay != null &&
        delay >= 0 &&
        (adviceChanged ||
            (due && (delay != _delay || _comparison != comparison)))) {
      _delay = delay;
      _sinceDelay
        ..reset()
        ..start();
    } else if (!adviceChanged) {
      return;
    }
    _suggestIpv6 = suggestIpv6;
    _comparison = comparison;
    _publish();
  }

  void _updateJobs(List<JobProgress> jobs) {
    final active = jobs.where((job) =>
        job.type == JobType.transfer &&
        (job.state == JobState.inProgress || job.state == JobState.paused));
    String label = '';
    double? progress;
    if (active.isNotEmpty) {
      final job = active.first;
      final name =
          path.basename(job.jobName.isEmpty ? job.fileName : job.jobName);
      final verb = job.state == JobState.paused
          ? '已暂停'
          : job.isRemoteToLocal
              ? '接收'
              : '发送';
      label = active.length > 1 ? '文件传输 · ${active.length} 项' : '$verb $name';
      if (job.totalSize > 0 && active.length == 1) {
        progress = (job.percent.clamp(0, 1) * 100).floor() / 100;
      }
    }
    if (label == _transfer && progress == _progress) return;
    _transfer = label;
    _progress = progress;
    _publish();
  }

  void close() {
    if (!identical(_local[id], this)) return;
    _local.remove(id);
    _jobs?.cancel();
    unawaited(_send({'id': id, 'closed': true}));
  }
}
