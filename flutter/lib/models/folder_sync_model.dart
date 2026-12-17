import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/foundation.dart';
import 'package:path/path.dart' as path;
import 'sync_watch_filter.dart';

/// FFI key backed by `workspace-sync/folders.json` in the Rust side. The connection
/// manager and the client UI both write/read this file, so a record pushed to a peer
/// machine is visible to that machine's scheduler without restarting it.
const syncFoldersOption = 'workspace-sync-folders';

/// The in-memory folder-list key used by the first UI cut of this feature.
const legacySyncFoldersOption = 'workspace-sync-folders-v1';

/// The one-peer list used by the per-contact sync panel before this page existed.
const legacyFolderSyncOption = 'workspace-folder-pairs-v1';

const folderSyncModes = {'both': '双向同步', 'send': '仅发送', 'receive': '仅接收'};

/// New folders get a long idle check: a file event syncs immediately, so the periodic
/// scan only has to cover missed events and peers whose client is not running.
const int defaultIdleInterval = 300;
const bool defaultSyncDeletions = true;

/// One participating computer and the directory it exposes to the folder.
@immutable
class SyncTarget {
  final String peer, root, hostname;
  const SyncTarget({required this.peer, required this.root, this.hostname = ''});

  static String validHostname(String peer, Object? value) {
    if (value is! String) return '';
    final name = value.trim();
    if (name.isEmpty || name.length > 255 ||
        name.toLowerCase() == peer.trim().toLowerCase() ||
        name.replaceAll(' ', '') == peer.trim() ||
        RegExp(r'[\x00-\x1f\x7f-\x9f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]')
            .hasMatch(name)) return '';
    return name;
  }

  factory SyncTarget.fromJson(Map<String, dynamic> v) {
    final peer = v['peer'] as String;
    return SyncTarget(peer: peer, root: v['root'] as String,
        hostname: validHostname(peer, v['hostname']));
  }
  Map<String, dynamic> toJson() {
    final name = validHostname(peer, hostname);
    return {'peer': peer, 'root': root, if (name.isNotEmpty) 'hostname': name};
  }
  @override
  bool operator ==(Object other) =>
      other is SyncTarget && other.peer == peer && other.root == root &&
          other.hostname == hostname;
  @override
  int get hashCode => Object.hash(peer, root, hostname);
}

/// A replicated folder record. Every participant stores the same participant list and
/// each host derives its own local root from its entry. The owner edits the record;
/// every host schedules direct pair syncs with the other participants.
@immutable
class SyncFolder {
  final String id, name, owner, mode;
  final int revision;
  /// Idle check cadence. A local change triggers a round immediately; this only
  /// bounds the fallback scan when nothing changes.
  final int interval;
  final bool paused, deletions, deleted;
  final List<SyncTarget> participants;
  /// Additional directories on the owner's machine that mirror this folder. The record
  /// is replicated unchanged so every replica sees the same definition, but only the
  /// owner's scheduler runs these local pairs.
  final List<String> localRoots;
  // Owner-local delivery state. Keep only device IDs, never former directory paths.
  final List<String> pendingRemovals;
  const SyncFolder(
      {required this.id,
      required this.name,
      required this.owner,
      required this.revision,
      required this.participants,
      this.localRoots = const [],
      this.pendingRemovals = const [],
      this.mode = 'both',
      this.interval = defaultIdleInterval,
      this.paused = false,
      this.deletions = defaultSyncDeletions,
      this.deleted = false});
  factory SyncFolder.fromJson(Map<String, dynamic> v) => SyncFolder(
      id: v['id'] as String,
      name: v['name'] as String,
      owner: v['owner'] as String,
      revision: v['revision'] as int,
      mode: v['mode'] as String,
      interval: v['interval'] as int,
      paused: v['paused'] as bool,
      deletions: v['deletions'] as bool? ?? false,
      deleted: v['deleted'] as bool? ?? false,
      pendingRemovals: List<String>.from(v['pending_removals'] as List? ?? []),
      localRoots: List<String>.from(v['local_roots'] as List? ?? const []),
      participants: (v['participants'] as List)
          .map((value) =>
              SyncTarget.fromJson(Map<String, dynamic>.from(value as Map)))
          .toList());
  Map<String, dynamic> toJson({bool local = false}) => {
        'id': id,
        'name': name,
        'owner': owner,
        'revision': revision,
        'mode': mode,
        'interval': interval,
        'paused': paused,
        'deletions': deletions,
        'deleted': deleted,
        'participants': participants.map((target) => target.toJson()).toList(),
        if (localRoots.isNotEmpty) 'local_roots': localRoots,
        if (local && (deleted || pendingRemovals.isNotEmpty))
          'pending_removals': pendingRemovals,
      };

  SyncTarget? targetFor(String peer) =>
      participants.where((target) => target.peer == peer).firstOrNull;

  bool _sameSettings(SyncFolder other) {
    if (name != other.name || owner != other.owner || mode != other.mode ||
        interval != other.interval || paused != other.paused ||
        deletions != other.deletions || deleted != other.deleted ||
        participants.length != other.participants.length) return false;
    for (var i = 0; i < participants.length; i++) {
      if (participants[i].peer != other.participants[i].peer ||
          participants[i].root != other.participants[i].root) return false;
    }
    if (localRoots.length != other.localRoots.length) return false;
    for (var i = 0; i < localRoots.length; i++) {
      if (localRoots[i] != other.localRoots[i]) return false;
    }
    return true;
  }

  // Replicas share the owner's definition, but native workers interpret mode
  // relative to the device that initiates this particular connection.
  String localMode(String self) => self == owner
      ? mode
      : switch (mode) {
          'send' => 'receive',
          'receive' => 'send',
          _ => mode,
        };

  bool syncsWith(String self, String peer) =>
      self != peer && (mode == 'both' || self == owner || peer == owner);

  /// The execution unit handed to the native sync worker. The define form carries the
  /// whole record; the sync form carries only this pair's roots.
  FolderPair pairFor(SyncTarget target, SyncTarget self,
          {String? definition}) =>
      FolderPair(
          id: definition == null
              ? '$id/${target.peer}'
              : '$id/${target.peer}/define',
          folderId: id,
          peer: target.peer,
          localRoot: self.root,
          remoteRoot: target.root,
          mode: localMode(self.peer),
          deletions: deletions,
          definition: definition);

  /// The status key of one mirror root. It is not a device id.
  String localPairKey(String root) => 'local:$root';

  /// One primary-root / mirror-root pair. Both roots are on this machine, so the pair
  /// always runs in both directions; the folder's remote mode does not apply.
  FolderPair localPair(SyncTarget self, String root) => FolderPair(
      // The native side bounds pair IDs to 256 bytes; keep the path out of it.
      id: '$id/local:${localRoots.indexOf(root)}',
      folderId: id,
      peer: localPairKey(root),
      localRoot: self.root,
      remoteRoot: root,
      mode: 'both',
      deletions: deletions,
      local: true);

  SyncFolder copyWith(
          {String? name,
          String? owner,
          int? revision,
          String? mode,
          int? interval,
          bool? paused,
          bool? deletions,
          bool? deleted,
          List<String>? pendingRemovals,
          List<String>? localRoots,
          List<SyncTarget>? participants}) =>
      SyncFolder(
          id: id,
          name: name ?? this.name,
          owner: owner ?? this.owner,
          revision: revision ?? this.revision,
          mode: mode ?? this.mode,
          interval: interval ?? this.interval,
          paused: paused ?? this.paused,
          deletions: deletions ?? this.deletions,
          deleted: deleted ?? this.deleted,
          pendingRemovals: pendingRemovals ?? this.pendingRemovals,
          localRoots: localRoots ?? this.localRoots,
          participants: participants ?? this.participants);

  void validate() {
    if (id.isEmpty || participants.isEmpty) {
      throw const FormatException('同步文件夹缺少参与者');
    }
    if (name.trim().isEmpty || owner.trim().isEmpty || revision < 1) {
      throw const FormatException('同步文件夹记录不完整');
    }
    final peers = <String>{};
    for (final target in participants) {
      if (target.peer.trim().isEmpty) {
        throw const FormatException('请选择参与同步的电脑');
      }
      if (!peers.add(target.peer)) {
        throw const FormatException('同一台电脑只能出现一次');
      }
      if (!path.posix.isAbsolute(target.root) &&
          !path.windows.isAbsolute(target.root)) {
        throw const FormatException('每台电脑上的目录必须是绝对路径');
      }
    }
    final mirrors = <String>{};
    for (final root in localRoots) {
      if (!mirrors.add(root)) {
        throw const FormatException('本机镜像目录不能重复');
      }
      if (!path.posix.isAbsolute(root) && !path.windows.isAbsolute(root)) {
        throw const FormatException('本机镜像目录必须是绝对路径');
      }
    }
    if (!folderSyncModes.containsKey(mode) ||
        interval < 15 ||
        interval > 86400) {
      throw const FormatException('空闲检查间隔须为 15 秒至 24 小时');
    }
  }
}

/// One local-root / remote-root job. A local mirror pair has both roots on this machine.
/// Produced from a folder and a target; it is never persisted on its own.
class FolderPair {
  final String id, folderId, peer, localRoot, remoteRoot, mode;
  final bool deletions, local;
  final String? definition;
  const FolderPair(
      {required this.id,
      required this.folderId,
      required this.peer,
      required this.localRoot,
      required this.remoteRoot,
      this.mode = 'both',
      this.deletions = false,
      this.definition,
      this.local = false});
  Map<String, dynamic> get request => {
        'pair_id': id,
        'folder_id': folderId,
        if (definition != null) 'operation': 'define',
        if (definition != null) 'definition': definition,
        'local_root': localRoot,
        'remote_root': remoteRoot,
        'mode': mode,
        'deletions': deletions
      };
}

abstract class FolderSyncRun {
  void Function(int upload, int download, int staged, int? total)? onProgress;
  Future<Map<String, dynamic>> get result;
  void cancel();
}

enum FolderPairOutcome { pending, synced, offline, failed }

/// Live state of one participating computer in one folder.
class FolderSyncStatus {
  int uploadBps = 0, downloadBps = 0;
  int? averageBps, totalBytes;
  int stagedBytes = 0;
  String? history, definitionError;
  bool busy = false;
  FolderPairOutcome outcome = FolderPairOutcome.pending;
  bool get failed =>
      outcome == FolderPairOutcome.failed || outcome == FolderPairOutcome.offline;
  DateTime? completed;
  String message = '等待同步';

  void _recordFailure(Object error) {
    final detail = (error is StateError ? error.message : error.toString()).trim();
    final offline = RegExp(
        r'^(?:Bad state:\s*)?(?:Connection Error\s*[:：]\s*)?Remote desktop is offline\.?$',
        caseSensitive: false).hasMatch(detail);
    outcome = offline ? FolderPairOutcome.offline : FolderPairOutcome.failed;
    message = offline ? '等待这台电脑上线后同步' : '本轮未完成，将自动重试\n$detail';
  }
}

/// Aggregate state of one folder round.
class SyncFolderStatus {
  bool busy = false, failed = false;
  DateTime? completed, next;
  String message = '等待同步';
  int sent = 0, received = 0, deleted = 0, conflicts = 0, held = 0;
}

/// Owns folder persistence, record refresh, watchers and the per-host scheduler.
///
/// Every participant schedules direct pair rounds with every other participant. The
/// native side holds a per-pair lease on the lower-ID device, so exactly one end runs a
/// pair at a time. There is no central host: a host that is not running NearDesk can
/// still be synced by any other participant whose client is running.
class FolderSyncModel extends ChangeNotifier {
  final Future<String> Function() read;
  final Future<void> Function(String records, String folderId, int expectedRevision) write;
  final FolderSyncRun Function(FolderPair) execute;
  final FolderSyncRun Function(FolderPair)? localExecute;
  final String Function() localId;
  final bool Function()? updatePending;
  final bool Function(bool busy)? claimScheduler;
  final void Function()? releaseScheduler;
  final String Function(String peer)? participantHostname;
  final Stream<FileSystemEvent> Function(String root)? watch;
  final Duration debounce;
  final DateTime Function() now;
  final _folders = <SyncFolder>[];
  final _statuses = <(String, String), FolderSyncStatus>{};
  final _folderStates = <String, SyncFolderStatus>{};
  final _runs = <String, FolderSyncRun>{};
  final _active = <FolderSyncRun, ({String folder, FolderPair pair})>{};
  // Record distribution is independent of data rounds: an offline peer must not block
  // data synchronization with the peers that are online.
  final _defineRuns = <String, FolderSyncRun>{};
  final _generation = <String, int>{};
  final _watchers = <String, StreamSubscription<FileSystemEvent>>{};
  final _watchTimers = <String, Timer>{};
  final _watchLandings = <String, SyncWatchLandings>{};
  final _followUps = <String, Timer>{};
  final _dirty = <String>{};
  // Consecutive transient round failures per folder, for the retry backoff.
  final _roundAttempts = <String, int>{};
  final _pendingDefine = <String, Set<String>>{};
  final _defineNext = <String, DateTime>{};
  // Consecutive failed record deliveries per folder/peer, for the retry backoff.
  final _defineAttempts = <String, int>{};
  Future<void>? _removalWrite;
  Timer? _timer;
  String _lastRaw = '';
  bool _loading = false;
  bool _refreshing = false;
  bool _disposed = false;
  bool _waitingForUpdate = false;
  bool _ownsScheduler = false;
  bool loaded = false;
  bool saving = false;
  String? error;

  FolderSyncModel(
      {required this.read,
      required this.write,
      required this.execute,
      this.localExecute,
      required this.localId,
      this.updatePending,
      this.claimScheduler,
      this.releaseScheduler,
      this.participantHostname,
      DateTime Function()? now,
      this.watch,
      this.debounce = const Duration(milliseconds: 800)})
      : now = now ?? DateTime.now;

  /// Active folders this host owns or participates in. A record pushed to a host that
  /// was removed from the participant list stays on disk for history but is not shown:
  /// that host no longer has a local root or a scheduler for it.
  List<SyncFolder> get folders {
    final id = localId();
    return List.unmodifiable(_folders.where((folder) =>
        !folder.deleted &&
        id.isNotEmpty &&
        (folder.owner == id || folder.targetFor(id) != null)));
  }

  String get deviceId => localId();

  SyncFolder? _find(String id) =>
      _folders.where((folder) => folder.id == id).firstOrNull;
  SyncFolder? _findActive(String id) {
    final folder = _find(id);
    return folder == null || folder.deleted ? null : folder;
  }

  SyncTarget? _selfTarget(SyncFolder folder) {
    final id = localId();
    return id.isEmpty ? null : folder.targetFor(id);
  }

  FolderSyncStatus targetStatus(String folderId, String peer) =>
      _statuses.putIfAbsent((folderId, peer), () {
        final folder = _find(folderId);
        return FolderSyncStatus()
          ..message = folder?.paused == true ? '已暂停' : '等待同步';
      });

  SyncFolderStatus folderStatus(String id) =>
      _folderStates.putIfAbsent(id, SyncFolderStatus.new);

  bool get waitingForUpdate => _waitingForUpdate;

  int pendingDefinitions(String folderId) =>
      _pendingDefine[folderId]?.length ?? 0;

  bool hasSessionWith(String peer) =>
      _active.values.any((task) => task.pair.peer == peer) ||
      _defineRuns.keys.any((key) => key.endsWith('/$peer/define'));

  // ===...=== loading, persistence and record refresh ====================

  Future<void> load({bool schedule = true}) async {
    if (_disposed) return;
    if (schedule) {
      _timer ??= Timer.periodic(const Duration(seconds: 5), (_) => tick());
    }
    if (loaded || _loading) return;
    _loading = true;
    try {
      final raw = await read();
      if (_disposed) return;
      final folders = _validatedFolders(raw);
      _folders.addAll(folders);
      _lastRaw = raw;
      error = null;
      loaded = true;
      _resetStates();
      _pendingOwnedFolders();
      _restartWatchers();
      if (_timer != null) tick();
    } catch (e) {
      error = '无法读取同步文件夹：$e';
    } finally {
      _loading = false;
    }
    if (!_disposed) notifyListeners();
  }

  List<SyncFolder> _validatedFolders(String raw) {
    if (raw.trim().isEmpty) return [];
    final values = jsonDecode(raw);
    if (values is Map && values['error'] is String) {
      throw FormatException(values['error'] as String);
    }
    if (values is! List) throw const FormatException('同步文件夹配置须为列表');
    if (values.isNotEmpty && localId().isEmpty) {
      throw const FormatException('正在等候本机设备 ID');
    }
    final folders = values.map((v) {
      final record = Map<String, dynamic>.from(v as Map);
      final folder = SyncFolder.fromJson(record);
      if (folder.deleted && folder.owner == localId() &&
          !record.containsKey('pending_removals')) {
        // Old tombstones did not record acknowledgements. Deliver them once.
        return folder.copyWith(pendingRemovals: [
          for (final target in folder.participants)
            if (target.peer != folder.owner) target.peer,
        ]);
      }
      return folder;
    }).toList();
    final ids = <String>{};
    for (final folder in folders) {
      folder.validate();
      if (!ids.add(folder.id)) throw const FormatException('重复的同步文件夹');
    }
    _checkOverlaps(folders);
    return folders;
  }

  Future<void> save(SyncFolder folder) async {
    final cleanup = _removalWrite;
    if (cleanup != null) await cleanup.catchError((Object _) {});
    folder.validate();
    if (folder.owner != localId()) {
      throw const FormatException('只有创建该同步文件夹的电脑才能修改设置');
    }
    final self = _selfTarget(folder);
    if (self == null) {
      throw const FormatException('本机不在该同步文件夹中');
    }
    final mine = [self.root, if (folder.owner == localId()) ...folder.localRoots];
    for (var i = 0; i < mine.length; i++) {
      for (var j = i + 1; j < mine.length; j++) {
        if (_overlap(mine[i], mine[j])) {
          throw const FormatException('本机同步目录与镜像目录不能重叠');
        }
      }
    }
    for (final other in _folders) {
      if (other.id == folder.id || other.deleted) continue;
      final otherSelf = _selfTarget(other);
      if (otherSelf == null) continue;
      final others = [
        otherSelf.root,
        if (other.owner == localId()) ...other.localRoots,
      ];
      for (final a in mine) {
        for (final b in others) {
          if (_overlap(a, b)) {
            throw const FormatException('本机同步目录不能与其他同步文件夹重叠');
          }
        }
      }
    }
    final next = [..._folders];
    final index = next.indexWhere((candidate) => candidate.id == folder.id);
    if (index < 0) {
      next.add(folder);
    } else {
      final previous = next[index];
      if (previous.deleted || previous.owner != folder.owner ||
          previous.revision != folder.revision) {
        throw const FormatException('同步文件夹设置已更新，请重新打开后修改');
      }
      final removed = {
        ...previous.pendingRemovals,
        ...previous.participants.map((p) => p.peer),
      }
        ..removeAll(folder.participants.map((p) => p.peer));
      folder = folder.copyWith(
          revision: previous.revision + 1, pendingRemovals: removed.toList());
      next[index] = folder;
    }
    await _persist(next, folder.id, index < 0 ? 0 : folder.revision - 1);
    if (_disposed) return;
    _cancelFolder(folder.id);
    _resetFolderState(folder);
    _markPending(folder);
    _restartWatchers();
    notifyListeners();
    tick();
  }

  Future<void> remove(String id) async {
    final cleanup = _removalWrite;
    if (cleanup != null) await cleanup.catchError((Object _) {});
    final folder = _findActive(id);
    if (folder == null) return;
    if (folder.owner != localId()) {
      throw const FormatException('只有创建该同步文件夹的电脑才能移除它');
    }
    final recipients = {
      ...folder.pendingRemovals,
      for (final target in folder.participants)
        if (target.peer != folder.owner) target.peer,
    };
    final tombstone = folder.copyWith(deleted: true, paused: true,
        revision: folder.revision + 1, pendingRemovals: recipients.toList());
    final next = [..._folders];
    final index = next.indexWhere((candidate) => candidate.id == id);
    next[index] = tombstone;
    await _persist(next, id, folder.revision);
    if (_disposed) return;
    _cancelFolder(id);
    _statuses.removeWhere((key, _) => key.$1 == id);
    _folderStates.remove(id);
    for (final key in _watchers.keys
        .where((key) => key == id || key.startsWith('$id:local:'))
        .toList()) {
      _watchers.remove(key)?.cancel();
    }
    _watchTimers.remove(id)?.cancel();
    _followUps.remove(id)?.cancel();
    _dirty.remove(id);
    _markPending(tombstone);
    notifyListeners();
    tick();
  }

  Future<void> _persist(List<SyncFolder> next, String id, int expectedRevision) async {
    if (!loaded || saving || _disposed) {
      throw StateError('同步文件夹尚未就绪，请稍后重试');
    }
    saving = true;
    notifyListeners();
    try {
      final raw = jsonEncode(next.map((folder) => folder.toJson(local: true)).toList());
      await write(raw, id, expectedRevision);
      if (_disposed) return;
      _folders
        ..clear()
        ..addAll(next);
      _lastRaw = raw;
      error = null;
    } finally {
      saving = false;
      if (!_disposed) notifyListeners();
    }
  }

  void _resetStates() {
    _statuses.clear();
    _folderStates.clear();
    for (final folder in _folders.where((folder) => !folder.deleted)) {
      _resetFolderState(folder);
    }
  }

  void _resetFolderState(SyncFolder folder) {
    _statuses.removeWhere((key, _) => key.$1 == folder.id);
    _folderStates[folder.id] = SyncFolderStatus()
      ..message = folder.paused ? '已暂停' : '等待同步';
    final self = _selfTarget(folder);
    for (final target in folder.participants) {
      if (target.peer == self?.peer) continue;
      _statuses[(folder.id, target.peer)] = FolderSyncStatus()
        ..message = folder.paused ? '已暂停' : '等待同步';
    }
    if (folder.owner == localId()) {
      for (final root in folder.localRoots) {
        _statuses[(folder.id, folder.localPairKey(root))] = FolderSyncStatus()
          ..message = folder.paused ? '已暂停' : '等待同步';
      }
    }
  }

  void _pendingOwnedFolders() {
    final id = localId();
    if (id.isEmpty) return;
    for (final folder in _folders) {
      if (folder.owner == id) {
        _markPending(folder);
      }
    }
  }

  void _markPending(SyncFolder folder) {
    final id = localId();
    if (id.isEmpty) return;
    _pendingDefine[folder.id] = {
      ...folder.pendingRemovals,
      if (!folder.deleted) ...folder.participants.map((target) => target.peer),
    }..remove(id);
    _defineNext.removeWhere((key, _) => key.startsWith('${folder.id}/'));
    _defineAttempts.removeWhere((key, _) => key.startsWith('${folder.id}/'));
  }

  /// Only the owner can publish a new revision. Lookups use already known peer
  /// information so an unavailable participant cannot delay the local edit.
  Future<void> refreshParticipantHostnames() async {
    final resolve = participantHostname;
    final owner = localId();
    if (_disposed || !loaded || saving || resolve == null || owner.isEmpty) return;
    for (final id in _folders.where((f) => !f.deleted && f.owner == owner)
        .map((f) => f.id).toList()) {
      if (_disposed || saving) return;
      final index = _folders.indexWhere((f) => f.id == id);
      if (index < 0) continue;
      final folder = _folders[index];
      if (folder.deleted || folder.owner != localId()) continue;
      final participants = folder.participants.map((target) {
        final name = SyncTarget.validHostname(target.peer, resolve(target.peer));
        if (name.isEmpty || name.toLowerCase() == target.hostname.toLowerCase()) {
          return target;
        }
        return SyncTarget(peer: target.peer, root: target.root, hostname: name);
      }).toList();
      if (listEquals(participants, folder.participants)) continue;
      final updated = folder.copyWith(participants: participants, revision: folder.revision + 1);
      try {
        await _persist([..._folders]..[index] = updated, id, folder.revision);
      } catch (e) {
        // A concurrent edit wins. The next scheduler tick reads it before retrying.
        debugPrint('Could not refresh sync participant hostnames for $id: $e');
        continue;
      }
      if (_disposed) return;
      _markPending(updated);
      notifyListeners();
    }
  }

  /// Picks up records the peer pushed through its connection manager. The record file is
  /// shared by the client and the connection manager; reading it here is what lets a
  /// machine that did not create the folder start its own scheduler.
  Future<void> _refreshExternal() async {
    if (_disposed || !loaded || saving || _refreshing) return;
    _refreshing = true;
    final previousRaw = _lastRaw;
    try {
      final raw = await read();
      if (_disposed || saving || _lastRaw != previousRaw) return;
      if (raw == _lastRaw) {
        if (error != null) {
          error = null;
          notifyListeners();
        }
        return;
      }
      if (raw.trim().isEmpty) return;
      final folders = _validatedFolders(raw);
      final incoming = {for (final folder in folders) folder.id: folder};
      _lastRaw = raw;
      error = null;
      final next = <SyncFolder>[];
      final changed = <String>{};
      final labelsChanged = <String>{};
      final removed = <String>{};
      final selfId = localId();
      for (final local in _folders) {
        final remote = incoming[local.id];
        if (remote == null) {
          if (local.owner == selfId) {
            next.add(local);
          } else {
            removed.add(local.id);
          }
          continue;
        }
        if (jsonEncode(remote.toJson()) != jsonEncode(local.toJson())) {
          // The owner is authoritative for its own record: an equal revision read
          // back from disk (or a stale external view) must not undo a local edit.
          final accept = local.owner == selfId
              ? remote.revision > local.revision
              : remote.revision >= local.revision;
          if (accept) {
            next.add(remote);
            if (!remote.deleted && local._sameSettings(remote)) {
              labelsChanged.add(local.id);
            } else {
              changed.add(local.id);
            }
            if (remote.deleted) removed.add(remote.id);
          } else {
            next.add(local);
          }
        } else {
          next.add(local);
        }
      }
      final existing = _folders.map((folder) => folder.id).toSet();
      for (final remote in incoming.values) {
        if (existing.contains(remote.id)) continue;
        next.add(remote);
        changed.add(remote.id);
        if (remote.deleted) removed.add(remote.id);
      }
      if (changed.isEmpty && removed.isEmpty && labelsChanged.isEmpty) {
        notifyListeners();
        return;
      }
      for (final id in {...changed, ...removed}) {
        _cancelFolder(id);
        _statuses.removeWhere((key, _) => key.$1 == id);
        _folderStates.remove(id);
        _defineNext.removeWhere((key, _) => key.startsWith('$id/'));
        _defineAttempts.removeWhere((key, _) => key.startsWith('$id/'));
      }
      for (final id in removed) {
        _watchers.remove(id)?.cancel();
        _watchTimers.remove(id)?.cancel();
        _followUps.remove(id)?.cancel();
        _dirty.remove(id);
        _pendingDefine.remove(id);
      }
      _folders
        ..clear()
        ..addAll(next);
      for (final id in {...changed, ...labelsChanged}) {
        final folder = _find(id);
        if (changed.contains(id) && folder != null && !folder.deleted) _resetFolderState(folder);
        if (folder != null && folder.owner == selfId) _markPending(folder);
      }
      if (changed.isNotEmpty || removed.isNotEmpty) _restartWatchers();
      notifyListeners();
      tick();
    } catch (e) {
      if (!_disposed) {
        error = '无法读取同步文件夹：$e';
        notifyListeners();
      }
    } finally {
      _refreshing = false;
    }
  }

  static bool _overlap(String first, String second) {
    final a = path.normalize(first), b = path.normalize(second);
    return path.equals(a, b) || path.isWithin(a, b) || path.isWithin(b, a);
  }

  void _checkOverlaps(List<SyncFolder> folders) {
    final selfId = localId();
    if (selfId.isEmpty) return;
    final roots = <String>[];
    for (final folder in folders) {
      if (folder.deleted) continue;
      final self = folder.targetFor(selfId);
      if (self == null) continue;
      final localRoots =
          folder.owner == selfId ? folder.localRoots : const <String>[];
      for (final root in [self.root, ...localRoots]) {
        for (final other in roots) {
          if (_overlap(root, other)) {
            throw const FormatException('本机同步目录之间不能重叠');
          }
        }
        roots.add(root);
      }
    }
  }

  // ===...=== scheduling =================================================

  bool _deferForUpdate() {
    final pending = updatePending?.call() ?? false;
    if (pending == _waitingForUpdate) return pending;
    _waitingForUpdate = pending;
    for (final folder in _folders) {
      // Invalidate late results and close only sessions opened by this scheduler.
      // Native mutations keep their own activity lease through the safe boundary.
      if (pending) _cancelFolder(folder.id);
      if (folder.deleted || folder.paused) continue;
      final message = pending ? '本机 NearDesk 更新就绪，同步将自动恢复' : '等待同步';
      folderStatus(folder.id)
        ..next = null
        ..failed = false
        ..message = message;
      for (final target in folder.participants) {
        if (target.peer == localId()) continue;
        targetStatus(folder.id, target.peer)
          ..busy = false
          ..outcome = FolderPairOutcome.pending
          ..uploadBps = 0
          ..downloadBps = 0
          ..message = message;
      }
      if (folder.owner == localId()) {
        for (final root in folder.localRoots) {
          targetStatus(folder.id, folder.localPairKey(root))
            ..busy = false
            ..outcome = FolderPairOutcome.pending
            ..uploadBps = 0
            ..downloadBps = 0
            ..message = message;
        }
      }
    }
    if (!pending) _defineNext.clear();
    notifyListeners();
    return pending;
  }

  void tick() {
    if (_disposed || saving) return;
    if (claimScheduler != null) {
      _ownsScheduler = claimScheduler!(_active.isNotEmpty || _defineRuns.isNotEmpty ||
          _removalWrite != null || _folderStates.values.any((state) => state.busy));
      if (!_ownsScheduler) {
        if (loaded) unawaited(_refreshExternal());
        return;
      }
    }
    if (!loaded) {
      unawaited(load(schedule: false));
      return;
    }
    if (_folders.isNotEmpty && _deferForUpdate()) return;
    unawaited(_refreshExternal().then((_) => refreshParticipantHostnames()));
    if (watch != null) {
      for (final folder in _folders) {
        if (folder.deleted) continue;
        final self = _selfTarget(folder);
        if (self == null || folder.paused) continue;
        final keys = <String>[folder.id];
        if (folder.owner == self.peer) {
          for (final root in folder.localRoots) {
            keys.add('${folder.id}:local:$root');
          }
        }
        if (keys.any((key) => !_watchers.containsKey(key))) {
          _watchFolder(folder);
        }
      }
    }
    for (final folder in _folders) {
      if (_active.length < 2 && !folder.deleted && !folder.paused && !_busy(folder.id)) {
        final next = folderStatus(folder.id).next;
        if (next == null || !now().isBefore(next)) {
          unawaited(_runRound(folder));
          // Give the initial scan a head start. Repeated rechecks must still
          // distribute the folder to a newly joined computer.
          if (next == null && folder.pendingRemovals.isEmpty) continue;
        }
      }
      final pending = _pendingDefine[folder.id];
      if (pending != null && pending.isNotEmpty && _defineRuns.length < 2) {
        unawaited(_runPendingDefinition(folder));
      }
    }
  }

  bool syncNow(String id) {
    if (_disposed || saving || !loaded || _deferForUpdate()) return false;
    final folder = _findActive(id);
    if (folder == null || folder.paused || _selfTarget(folder) == null) return false;
    if (_busy(id)) {
      _dirty.add(id);
      return true;
    }
    folderStatus(id).next = null;
    tick();
    return claimScheduler == null || _ownsScheduler;
  }

  void peerCameOnline(String peer) {
    if (_disposed || !loaded) return;
    for (final folder in folders) {
      if (folder.targetFor(peer) == null ||
          !folder.syncsWith(localId(), peer)) continue;
      // A returning participant should receive its record promptly even when the
      // folder is paused, without starting a data round.
      _defineNext.remove('${folder.id}/$peer');
      if (folder.paused) continue;
      if (_busy(folder.id)) {
        _dirty.add(folder.id);
      } else {
        folderStatus(folder.id).next = now();
      }
    }
  }

  bool _folderBusy(String id) =>
      _active.values.any((active) => active.folder == id);

  bool _busy(String id) => folderStatus(id).busy || _folderBusy(id);

  bool _isCurrent(String id, int generation) =>
      !_disposed &&
      (_generation[id] ?? 0) == generation &&
      _folders.any((folder) => folder.id == id);

  Future<void> _runRound(SyncFolder folder) async {
    if (_waitingForUpdate || (claimScheduler != null && !_ownsScheduler)) return;
    final self = _selfTarget(folder);
    if (self == null) return;
    final generation = _generation[folder.id] ?? 0;
    final state = folderStatus(folder.id);
    state
      ..busy = true
      ..failed = false
      ..sent = 0
      ..received = 0
      ..deleted = 0
      ..conflicts = 0
      ..held = 0
      ..message = '正在连接并扫描目录…';
    notifyListeners();
    var failed = false, ran = 0, skipped = 0;
    var recheck = false, relayChanges = false;
    final landings = SyncWatchLandings();
    _watchLandings[folder.id] = landings;
    // Keep scans of a shared root serial. An unavailable laptop from the last
    // round should not delay the other online replicas on every edit.
    final peers = folder.participants.where((t) => folder.syncsWith(self.peer, t.peer));
    final localTargets = <SyncTarget>[];
    if (localExecute != null && folder.owner == self.peer) {
      for (final root in folder.localRoots) {
        localTargets.add(SyncTarget(peer: folder.localPairKey(root), root: root));
      }
    }
    final targets = [
      ...peers.where((t) => !targetStatus(folder.id, t.peer).failed),
      // Mirror roots are always reachable; an offline peer must not delay them.
      ...localTargets,
      ...peers.where((t) => targetStatus(folder.id, t.peer).failed),
    ];
    // A record's peer id is attacker-controlled; only the target objects this
    // scheduler synthesized from the owner's own mirror roots may enter the local
    // runner.
    try {
      for (final target in targets) {
        if (_deferForUpdate() || !_isCurrent(folder.id, generation)) return;
        final pair = localTargets.any((local) => identical(local, target))
            ? folder.localPair(self, target.root)
            : folder.pairFor(target, self);
        try {
          final result = await _runPair(folder, target, pair, generation);
          if (!_isCurrent(folder.id, generation)) return;
          for (final entry in result['landed_partials'] as List? ?? const []) {
            if (entry is! List || entry.length != 3 || entry[0] is! bool ||
                entry[1] is! String || entry[2] is! String) continue;
            final push = entry[0] as bool;
            if (!push || pair.local) {
              landings.confirm(push ? pair.remoteRoot : pair.localRoot, entry[1], entry[2]);
            }
          }
          if (result['skipped'] == true) {
            skipped++;
            final status = targetStatus(folder.id, target.peer);
            status
              ..stagedBytes = 0
              ..totalBytes = null
              ..averageBps = null
              ..outcome = FolderPairOutcome.pending
              ..message = '另一台电脑正在同步，本轮跳过';
            notifyListeners();
            continue;
          }
          if (ran > 0 && folder.mode == 'both' && _canChangeLocalFiles(result)) {
            relayChanges = true;
          }
          ran++;
          recheck |= result['recheck'] == true;
          _merge(state, result);
          if (result['error'] != null) {
            failed = true;
          }
        } catch (_) {
          if (!_isCurrent(folder.id, generation)) return;
          failed = true;
        }
      }
    } finally {
      if (identical(_watchLandings[folder.id], landings)) {
        _watchLandings.remove(folder.id);
      }
      if (_isCurrent(folder.id, generation)) {
        final transient = failed || skipped > 0 || recheck || relayChanges;
        if (!transient) _roundAttempts.remove(folder.id);
        state
          ..busy = false
          ..failed = failed
          ..next = now().add(transient
              ? _retryDelay(folder, failed)
              : Duration(seconds: folder.interval));
        if (failed) {
          final outcomes = targets.map((t) => targetStatus(folder.id, t.peer).outcome);
          final counts = <FolderPairOutcome, int>{};
          for (final outcome in outcomes) {
            counts.update(outcome, (n) => n + 1, ifAbsent: () => 1);
          }
          const labels = {
            FolderPairOutcome.synced: '已同步',
            FolderPairOutcome.offline: '待上线',
            FolderPairOutcome.failed: '待重试',
            FolderPairOutcome.pending: '待核对',
          };
          state.message = [
            for (final entry in labels.entries)
              if (counts.containsKey(entry.key)) '${counts[entry.key]} 台${entry.value}',
          ].join(' · ');
        } else if (ran == 0 && skipped > 0) {
          state.message = '另一台电脑正在同步，本轮跳过';
        } else if (state.held > 0) {
          state.message = '有 ${state.held} 项待核对，后台会自动复查';
        } else if (recheck) {
          state.message = '正在自动核对目录改动';
        } else if (skipped > 0) {
          state.message = '已核对 $ran 台电脑，另有 $skipped 台正在同步，将自动重试';
        } else if (relayChanges) {
          state.message = '发送 ${state.sent} · 接收 ${state.received} · 删除 ${state.deleted}；将自动核对其余电脑';
        } else {
          state.completed = now();
          state.message = '同步已完成 · 已与 $ran 台电脑核对';
        }
        if (landings.needsFollowUp) _dirty.add(folder.id);
        _afterRound(folder.id);
        notifyListeners();
      } else if (!_disposed) {
        tick();
      }
    }
  }

  /// A lease held by the other end is released when that round ends, so a skipped
  /// pair is retried in seconds. A failed connection backs off exponentially, but
  /// never slower than the folder's idle check.
  Duration _retryDelay(SyncFolder folder, bool failed) {
    final idle = Duration(seconds: folder.interval);
    if (!failed) {
      const soon = Duration(seconds: 5);
      return soon < idle ? soon : idle;
    }
    final attempt =
        ((_roundAttempts[folder.id] ?? 0) + 1).clamp(1, 6).toInt();
    _roundAttempts[folder.id] = attempt;
    final backoff = Duration(seconds: (5 << (attempt - 1)).clamp(5, 60).toInt());
    return backoff < idle ? backoff : idle;
  }

  Future<Map<String, dynamic>> _runPair(SyncFolder folder, SyncTarget target,
      FolderPair pair, int generation) async {
    final status = targetStatus(folder.id, target.peer);
    status
      ..busy = true
      ..outcome = FolderPairOutcome.pending
      ..message = pair.local ? '正在镜像本机目录…' : '正在连接并扫描目录…'
      ..uploadBps = 0
      ..downloadBps = 0
      ..averageBps = null
      ..stagedBytes = 0
      ..totalBytes = null;
    notifyListeners();
    FolderSyncRun? run;
    try {
      final factory = pair.local ? localExecute : execute;
      if (factory == null) throw StateError('本机镜像同步不可用');
      run = factory(pair);
      _runs[pair.id] = run;
      _active[run] = (folder: folder.id, pair: pair);
      run.onProgress = (upload, download, staged, total) {
        if (_disposed || !identical(_runs[pair.id], run)) return;
        if (status.uploadBps == upload &&
            status.downloadBps == download &&
            status.stagedBytes == staged &&
            status.totalBytes == total) return;
        status
          ..uploadBps = upload
          ..downloadBps = download
          ..stagedBytes = staged
          ..totalBytes = total;
        if (total != null) {
          status.message = staged >= total ? '正在核对同步结果…' : '正在同步文件…';
        }
        notifyListeners();
      };
      notifyListeners();
      final result = await run.result;
      if (_isCurrent(folder.id, generation) &&
          identical(_runs[pair.id], run)) {
        if (result['skipped'] == true) {
          status.message = '另一台电脑正在同步，本轮跳过';
        } else {
          _applyResult(status, result);
        }
      }
      return result;
    } catch (e) {
      if (_isCurrent(folder.id, generation) &&
          identical(_runs[pair.id], run)) {
        status._recordFailure(e);
      }
      rethrow;
    } finally {
      run?.onProgress = null;
      final owned = run != null && identical(_runs[pair.id], run);
      if (owned) {
        _runs.remove(pair.id);
        _active.remove(run);
      }
      if (!_disposed &&
          _isCurrent(folder.id, generation) &&
          (run == null || owned)) {
        status
          ..busy = false
          ..uploadBps = 0
          ..downloadBps = 0;
        notifyListeners();
      }
    }
  }

  Future<void> _runPendingDefinition(SyncFolder folder) async {
    final pending = _pendingDefine[folder.id];
    if (pending == null || pending.isEmpty) return;
    final self = _selfTarget(folder);
    if (self == null) return;
    for (final peer in pending) {
      // An offline participant must not monopolize this folder's deliveries.
      if (_defineRuns.containsKey('${folder.id}/$peer/define')) continue;
      final retry = _defineNext['${folder.id}/$peer'];
      if (retry != null && now().isBefore(retry)) continue;
      final target = folder.targetFor(peer) ?? SyncTarget(peer: peer, root: '');
      await _runDefinition(folder, target, self);
      return;
    }
  }

  /// A failed record delivery is retried after 30 s, doubling up to five minutes.
  /// An offline participant can stay away for days; a fixed 30 s retry kept opening
  /// a file session every half minute for as long as the client ran.
  Duration _defineRetryDelay(String key) {
    final attempt = ((_defineAttempts[key] ?? 0) + 1).clamp(1, 6).toInt();
    _defineAttempts[key] = attempt;
    return Duration(seconds: (30 << (attempt - 1)).clamp(30, 300).toInt());
  }

  Future<void> _runDefinition(
      SyncFolder folder, SyncTarget target, SyncTarget self) async {
    final removed = folder.pendingRemovals.contains(target.peer);
    final definition = removed
        ? folder.copyWith(deleted: true, paused: true, participants: [self])
        : folder;
    final pair = folder.pairFor(target, self,
        definition: jsonEncode(definition.toJson()));
    final defineKey = '${folder.id}/${target.peer}';
    final generation = _generation[folder.id] ?? 0;
    bool currentRevision() => _isCurrent(folder.id, generation) &&
        _find(folder.id)?.revision == folder.revision;
    FolderSyncRun? run;
    try {
      run = execute(pair);
      _defineRuns[pair.id] = run;
      final result = await run.result;
      if (!currentRevision()) return;
      if (result['error'] != null || result['defined'] != true) {
        throw StateError(result['error'] ?? '对方未确认同步文件夹配置');
      }
      if (removed) {
        if (saving) return;
        final next = [..._folders];
        final index = next.indexWhere((item) => item.id == folder.id);
        final current = next[index];
        next[index] = current.copyWith(pendingRemovals:
            current.pendingRemovals.where((peer) => peer != target.peer).toList());
        final cleanup = _persist(next, folder.id, current.revision);
        _removalWrite = cleanup;
        try {
          await cleanup;
        } finally {
          _removalWrite = null;
        }
        if (!currentRevision()) return;
      }
      _statuses[(folder.id, target.peer)]?.definitionError = null;
      _pendingDefine[folder.id]?.remove(target.peer);
      if (_pendingDefine[folder.id]?.isEmpty == true) {
        _pendingDefine.remove(folder.id);
      }
      _defineNext.remove(defineKey);
      _defineAttempts.remove(defineKey);
    } catch (error) {
      if (currentRevision()) {
        if (!removed && !folder.deleted) {
          targetStatus(folder.id, target.peer).definitionError =
              error is StateError ? error.message : error.toString();
        }
        _defineNext[defineKey] = now().add(_defineRetryDelay(defineKey));
      }
    } finally {
      run?.onProgress = null;
      if (run != null && identical(_defineRuns[pair.id], run)) {
        _defineRuns.remove(pair.id);
      }
      if (!_disposed) notifyListeners();
    }
  }

  void _applyResult(FolderSyncStatus status, Map<String, dynamic> result) {
    status.stagedBytes = result['staged_bytes'] as int? ?? status.stagedBytes;
    status.totalBytes = result['total_bytes'] as int? ?? status.totalBytes;
    status.history = result['history'] as String?;
    final changes = [
      for (final (key, label) in const [
        ('sent', '发送'), ('received', '接收'), ('deleted', '删除'), ('conflicts', '冲突副本')
      ])
        if ((result[key] as int? ?? 0) > 0) '$label ${result[key]}',
    ];
    if (result['error'] != null) {
      status._recordFailure(result['error']);
    } else if ((result['held'] as int? ?? 0) > 0) {
      final sample = (result['sample'] as List? ?? []).join('、');
      status.message =
          '已保护 ${result['held']} 项，后台会自动复查。${sample.isEmpty ? '' : '涉及 $sample'}';
    } else if (result['recheck'] == true) {
      status.message = '正在自动核对目录改动';
    } else {
      status.completed = now();
      status.outcome = FolderPairOutcome.synced;
      status.message = '同步已完成';
      final bytes = result['bytes'] as int? ?? 0;
      final elapsed = result['elapsed_ms'] as int? ?? 0;
      if (bytes > 0 && elapsed > 0) {
        status.averageBps = (bytes * 1000 / elapsed).round();
      }
    }
    if (changes.isNotEmpty) status.message += ' · ${changes.join(' · ')}';
    final notice = result['notice'] as String?;
    if (notice != null && notice.isNotEmpty) {
      status.message += '\n$notice';
    }
  }

  bool _canChangeLocalFiles(Map<String, dynamic> result) =>
      (result['received'] as int? ?? 0) > 0 ||
      (result['deleted'] as int? ?? 0) > 0 ||
      (result['conflicts'] as int? ?? 0) > 0;

  void _merge(SyncFolderStatus state, Map<String, dynamic> result) {
    state.sent += result['sent'] as int? ?? 0;
    state.received += result['received'] as int? ?? 0;
    state.deleted += result['deleted'] as int? ?? 0;
    state.conflicts += result['conflicts'] as int? ?? 0;
    state.held += result['held'] as int? ?? 0;
  }

  // ===...=== file-event watchers ========================================

  void _restartWatchers() {
    for (final subscription in _watchers.values) {
      subscription.cancel();
    }
    _watchers.clear();
    for (final timer in _watchTimers.values) {
      timer.cancel();
    }
    _watchTimers.clear();
    for (final folder in _folders.where((folder) => !folder.deleted)) {
      _watchFolder(folder);
    }
  }

  /// The OS watch stream can end or error (buffer overflow, volume reconnect,
  /// unsupported root). [tick] re-creates a missing subscription, so a change is
  /// never left to the idle scan merely because the watcher died silently.
  void _watchFolder(SyncFolder folder) {
    if (claimScheduler != null && !_ownsScheduler) return;
    final stream = watch;
    final self = _selfTarget(folder);
    if (stream == null || _disposed || self == null || folder.paused) return;
    final roots = <String, String>{folder.id: self.root};
    if (folder.owner == self.peer) {
      for (final root in folder.localRoots) {
        roots['${folder.id}:local:$root'] = root;
      }
    }
    for (final entry in roots.entries) {
      _watchers.remove(entry.key)?.cancel();
      StreamSubscription<FileSystemEvent>? subscription;
      final filter = SyncWatchFilter(entry.value);
      try {
        subscription = stream(entry.value).listen(
          (event) {
            if (filter.rulesChanged(event)) {
              unawaited(filter.reload());
            } else if (filter.ignoreEvent(event) ||
                (_watchLandings[folder.id]?.defer(event) ?? false)) {
              return;
            }
            _onFileEvent(folder.id);
          },
          onError: (Object _) {
            if (identical(_watchers[entry.key], subscription)) {
              _watchers.remove(entry.key);
            }
            subscription?.cancel();
          },
          onDone: () {
            if (identical(_watchers[entry.key], subscription)) {
              _watchers.remove(entry.key);
            }
          },
        );
      } catch (_) {
        // Unsupported platform or a missing root; the idle scan still covers it.
        continue;
      }
      _watchers[entry.key] = subscription;
      unawaited(filter.reload());
    }
  }

  void _onFileEvent(String id) {
    final folder = _findActive(id);
    if (_disposed || folder == null || folder.paused) return;
    _watchTimers[id]?.cancel();
    _watchTimers[id] = Timer(debounce, () {
      _watchTimers.remove(id);
      _triggerEventSync(id);
    });
  }

  void _triggerEventSync(String id) {
    if (_disposed) return;
    final folder = _findActive(id);
    if (folder == null || folder.paused) return;
    if (_busy(id)) {
      _dirty.add(id);
      return;
    }
    unawaited(_runRound(folder));
  }

  /// A change can arrive after this round's final scan, and a skipped round reads
  /// nothing at all. Either way one more round settles it; that round performs no
  /// writes when nothing is left, so it cannot trigger itself.
  void _afterRound(String id) {
    if (!_dirty.remove(id)) return;
    _followUps[id]?.cancel();
    _followUps[id] = Timer(debounce, () {
      _followUps.remove(id);
      if (_disposed) return;
      final folder = _findActive(id);
      if (folder == null || folder.paused) return;
      if (_busy(id)) {
        // Keep the event pending until the round that won the slot finishes.
        _dirty.add(id);
        return;
      }
      unawaited(_runRound(folder));
    });
  }

  /// Invalidates in-flight results and asks their workers to stop. The runs stay in
  /// [_active] until their futures settle, so a replacement cannot race the retiring
  /// worker for the native folder lock.
  void _cancelFolder(String id) {
    _generation[id] = (_generation[id] ?? 0) + 1;
    for (final entry in _active.entries.toList()) {
      if (entry.value.folder != id) continue;
      entry.key.onProgress = null;
      entry.key.cancel();
    }
    for (final entry in _defineRuns.entries.toList()) {
      if (!entry.key.startsWith('$id/')) continue;
      entry.value.onProgress = null;
      entry.value.cancel();
      _defineRuns.remove(entry.key);
    }
    _folderStates[id]?.busy = false;
  }

  @override
  void dispose() {
    _disposed = true;
    final draining = releaseScheduler == null ? <Future<void>>[] :
        {..._runs.values, ..._defineRuns.values, ..._active.keys}
            .map((run) => run.result.then<void>((_) {}, onError: (Object _) {})).toList();
    _timer?.cancel();
    for (final subscription in _watchers.values) {
      subscription.cancel();
    }
    for (final timer in _watchTimers.values) {
      timer.cancel();
    }
    for (final timer in _followUps.values) {
      timer.cancel();
    }
    for (final run in _runs.values) {
      run.cancel();
    }
    for (final run in _defineRuns.values) {
      run.cancel();
    }
    _runs.clear();
    _defineRuns.clear();
    _active.clear();
    if (releaseScheduler != null) {
      if (draining.isEmpty) {
        releaseScheduler!();
      } else {
        unawaited(Future.wait(draining).then((_) => releaseScheduler!()));
      }
    }
    super.dispose();
  }
}

/// Converts the first UI cut's folder list (`local_root` plus `targets`) into replicated
/// records owned by this machine.
String migrateFirstFolders(String raw, String localId) {
  final values = jsonDecode(raw) as List;
  return jsonEncode(values.map((value) {
    final folder = Map<String, dynamic>.from(value as Map);
    return {
      'id': folder['id'] as String,
      'name': folder['name'] as String? ?? '同步文件夹',
      'owner': localId,
      'revision': 1,
      'mode': folder['mode'] as String? ?? 'both',
      'interval': folder['interval'] as int? ?? defaultIdleInterval,
      'paused': folder['paused'] as bool? ?? false,
      'deletions': folder['deletions'] as bool? ?? false,
      'deleted': false,
      'participants': [
        {'peer': localId, 'root': folder['local_root'] as String},
        ...(folder['targets'] as List).map((target) => {
              'peer': (target as Map)['peer'] as String,
              'root': target['root'] as String,
            }),
      ],
    };
  }).toList());
}

/// Converts the per-contact one-peer list. The old pair is already one local root plus
/// one remote root, so it becomes a two-participant folder owned by this machine.
String migrateLegacyFolders(String raw, String localId) {
  final values = jsonDecode(raw) as List;
  return jsonEncode(values.map((value) {
    final pair = Map<String, dynamic>.from(value as Map);
    return {
      'id': pair['id'] as String,
      'name': pair['name'] as String? ?? '同步文件夹',
      'owner': localId,
      'revision': 1,
      'mode': pair['mode'] as String? ?? 'both',
      'interval': pair['interval'] as int? ?? defaultIdleInterval,
      'paused': pair['paused'] as bool? ?? false,
      'deletions': pair['deletions'] as bool? ?? false,
      'deleted': false,
      'participants': [
        {'peer': localId, 'root': pair['local_root'] as String},
        {'peer': pair['peer'] as String, 'root': pair['remote_root'] as String},
      ],
    };
  }).toList());
}
