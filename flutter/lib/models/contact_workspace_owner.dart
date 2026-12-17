import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/foundation.dart';
import '../desktop/pages/workspace_data.dart';
import '../utils/multi_window_manager.dart' show openConversationWindow, openSshWindow, conversationWindowFor, rustDeskWinManager;
import '../generated_bridge.dart' if (dart.library.html) '../web/bridge.dart' show ConversationEntry;
import 'contact_model.dart';
import 'contact_workspace_bridge.dart';
import 'platform_model.dart';
import 'quick_transfer_model.dart';

/// The main window owns background work; conversation windows are replaceable views.
class ContactWorkspaceOwner extends ChangeNotifier {
  final List<WorkspaceHost> Function() hosts;
  final Future<void> Function(WorkspaceHost, WorkspaceAction) open;
  final Future<void> Function() refreshHosts;
  final Future<void> Function(String) verifyContact;
  final Future<String> Function(List<String>) readInbox;
  final Future<void> Function(WorkspaceHost, ContactConnectionAction)
      openConnection;
  Map<String, ContactSummary> _summaries = const {};
  Map<String, String> _agentQueued = {};
  Map<String, ContactSummary> get summaries => _summaries;
  String? _lastInbox;
  Timer? _timer;
  StreamSubscription<FileSystemEvent>? _history;
  String? _watchRoot;
  Timer? _coalesce;
  bool _refreshAgain = false;
  bool _polling = false, _disposed = false;
  String? _recordError, _pollError;
  String? _requestedSshPeer;
  String? get error => _recordError ?? _pollError;
  ContactWorkspaceOwner(
      {required this.hosts,
      required this.open,
      required this.openConnection,
      required this.verifyContact,
      required this.refreshHosts,
      this.readInbox = _readInbox}) {
    ContactWorkspaceBridge.handler = handle;
    QuickTransferManager.instance.onTransferChanged = _notifyPeer;
    _timer = Timer.periodic(const Duration(seconds: 2), (_) => refresh());
    refresh();
  }
  WorkspaceHost _host(String peer) =>
      hosts().where((h) => h.id == peer).firstOrNull ??
      WorkspaceHost(id: peer, name: peer, requiresVerification: true);

  static Future<String> _readInbox(List<String> ids) =>
      bind.mainGetCommon(key: 'contact-inbox:${jsonEncode(ids)}');

  void _watch(String? root) {
    if (kIsWeb || root == null || root == _watchRoot) return;
    _history?.cancel();
    _watchRoot = root;
    void lost() {
      if (_disposed || _watchRoot != root) return;
      _watchRoot = null;
      _timer ??= Timer.periodic(const Duration(seconds: 2), (_) => refresh());
    }
    try {
      _history = Directory(root).watch().listen((event) {
        bool relevant(String name) => name.endsWith('.events.jsonl') ||
            name.endsWith('.conversation.jsonl') || name.endsWith('.toml');
        if (relevant(event.path) || event is FileSystemMoveEvent &&
            event.destination != null && relevant(event.destination!)) {
          _coalesce ??= Timer(const Duration(milliseconds: 60), () { _coalesce = null; refresh(); });
        }
      }, onError: (Object _) => lost(), onDone: lost, cancelOnError: true);
      _timer?.cancel();
      _timer = null;
      _refreshAgain = true;
    } on FileSystemException { lost(); }
  }

  Future<void> refresh() async {
    if (_disposed) return;
    if (_polling) { _refreshAgain = true; return; }
    _polling = true;
    try {
      final ids = hosts().map((h) => h.id).take(500).toList();
      final raw = await readInbox(ids);
      if (_disposed) return;
      if (raw == _lastInbox && _watchRoot != null) return;
      final response = jsonDecode(raw) as Map;
      _watch(response['watch_root'] as String?);
      if (raw == _lastInbox) return;
      if (response['error'] != null) {
        throw ContactRequestException(response['error'].toString());
      }
      final next = <String, ContactSummary>{};
      final agentQueued = <String, String>{};
      final unreadable = <String>[];
      for (final row in response['contacts'] as List) {
        final value = Map<String, dynamic>.from(row);
        final peer = value['peer'] as String;
        if (value['error'] != null) {
          unreadable.add(peer);
          final previous = _summaries[peer];
          if (previous != null) next[peer] = previous;
        } else {
          next[peer] = ContactSummary.fromJson(value);
          final queued = value['agent_queued'];
          if (queued is String) {
            agentQueued[peer] = queued;
            if (_agentQueued[peer] != queued) {
              unawaited(QuickTransferManager.instance.outbox.wake(peer));
            }
          }
        }
      }
      final error = unreadable.isEmpty
          ? null
          : '无法读取联系人动态：${unreadable.join('、')}';
      _summaries = next;
      _agentQueued = agentQueued;
      _lastInbox = raw;
      _pollError = error;
      notifyListeners();
    } catch (e) {
      _lastInbox = null;
      final error = '无法读取联系人动态：$e';
      if (!_disposed && error != _pollError) {
        _pollError = error;
        notifyListeners();
      }
    } finally {
      _polling = false;
      if (_refreshAgain && !_disposed) {
        _refreshAgain = false;
        unawaited(refresh());
      }
    }
  }

  Future<dynamic> handle(Map<String, dynamic> request) async {
    if (request['action'] == 'ssh-hosts') {
      final selected = _requestedSshPeer;
      _requestedSshPeer = null;
      return {'hosts': hosts().map(contactHostJson).toList(), 'selected': selected};
    }
    final peer = request['peer'] as String? ?? '';
    if (peer.isEmpty || peer.length > 512) {
      throw const ContactRequestException('联系人无效');
    }
    if (request['action'] == 'send-files' &&
        !await bind.mainPeerHasPassword(id: peer)) {
      throw const ContactRequestException('请先验证对方的连接码和密码，再使用文件功能');
    }
    switch (request['action']) {
      case 'open-ssh':
        _requestedSshPeer = peer;
        await openSshWindow();
        return <String, dynamic>{};
      case 'ssh-verify':
        if (_host(peer).requiresVerification) await verifyContact(peer);
        return <String, dynamic>{};
      case 'ssh-authorize':
      case 'open-wsl':
        if (_host(peer).requiresVerification || !await bind.mainPeerHasPassword(id: peer)) {
          throw const ContactRequestException('请先验证这台电脑，再打开终端。');
        }
        if (request['action'] == 'open-wsl') {
          await rustDeskWinManager.newTerminal(peer, openWsl: true);
        }
        return <String, dynamic>{};
      case 'open-conversation':
        await openConversationWindow(peer);
        return <String, dynamic>{};
      case 'snapshot':
        final thread =
            jsonDecode(await bind.mainGetCommon(key: 'contact-thread:$peer'))
                as Map;
        if (thread['error'] != null) {
          throw ContactRequestException(thread['error'].toString());
        }
        final transfers = QuickTransferManager.instance.items
            .where((item) => item.peer == peer).toList(growable: false);
        return {
          'host': contactHostJson(_host(peer)),
          'thread': thread,
          if (request['terminal'] == true) 'ssh_profiles': bind.mainGetPeerOptionSync(id: peer, key: 'ssh-published-profiles'),
          'transfers': {
            for (final item in transfers)
              if (!item.done || item.failed) item.id: item.status,
          },
          'transfer_bytes': {
            for (final item in transfers)
              if (item.totalBytes != null)
                item.id: {'finished': item.finishedBytes, 'total': item.totalBytes},
          },
          'transfer_results': {
            for (final item in transfers)
              if (item.done)
                item.id: item.canceled
                    ? kConvStatusCanceled
                    : item.failed ? kConvStatusFailed : kConvStatusSent,
          },
          'transfer_paused': {
            for (final item in transfers)
              if (!item.done) item.id: item.paused,
          },
          'transfer_averages': {
            for (final item in transfers)
              if (item.done && item.averageLabel != null) item.id: item.averageLabel,
          },
        };
      case 'read':
        final versions = Map<String, dynamic>.from(request['versions'] as Map);
        if (versions.length > 1000 ||
            versions.values.any((v) => v is! String)) {
          throw const ContactRequestException('无效的已读记录');
        }
        await bind.mainSetPeerOption(
            id: peer, key: contactSeenOption, value: jsonEncode(versions));
        await refresh();
        return <String, dynamic>{};
      case 'send-text':
        final text = (request['text'] as String? ?? '').trim();
        if (text.isEmpty || text.length > 32768) {
          throw const ContactRequestException('消息不能为空，且不超过 32768 个字符');
        }
        await QuickTransferManager.instance.sendText(peer, text,
            markdown: request['markdown'] == true);
        await refresh();
        return <String, dynamic>{};
      case 'send-files':
        final paths = (request['paths'] as List).cast<String>();
        if (paths.isEmpty || paths.length > 1000) {
          throw const ContactRequestException('请选择 1 至 1000 个文件或目录');
        }
        await QuickTransferManager.instance.sendPaths(peer, paths, imageDraft: request['image_draft'] == true);
        await refresh();
        return <String, dynamic>{};
      case 'pause-transfer':
      case 'resume-transfer':
      case 'cancel-transfer':
        final entry = request['entry'] as String? ?? '';
        if (entry.isEmpty ||
            !QuickTransferManager.instance
                .control(request['action'] as String, peer, entry)) {
          throw const ContactRequestException('这条传输已经结束，请刷新会话');
        }
        return <String, dynamic>{};
      case 'open':
        final action = WorkspaceAction.values.byName(request['mode'] as String);
        await open(_host(peer), action);
        return <String, dynamic>{};
      case 'open-connection':
        final action =
            ContactConnectionAction.values.byName(request['mode'] as String);
        await openConnection(_host(peer), action);
        return <String, dynamic>{};
      case 'connection-options':
        await refreshHosts();
        return _connectionOptions(peer);
      case 'remember-password':
        final remember = request['remember'];
        if (remember is! bool) throw const ContactRequestException('连接设置无效');
        if (remember) {
          await bind.mainSetPeerOption(
              id: peer, key: 'remember-password', value: 'Y');
        } else {
          await bind.mainForgetPassword(id: peer);
        }
        return _connectionOptions(peer);
      case 'forget-password':
        await bind.mainForgetPassword(id: peer);
        return _connectionOptions(peer);
      case 'save-contact':
        final alias = (request['alias'] as String).trim();
        if (alias.length > 128) throw const ContactRequestException('备注名称过长');
        await bind.mainSetPeerAlias(id: peer, alias: alias);
        await bind.mainSetPeerOption(
            id: peer,
            key: contactMuteOption,
            value: request['muted'] == true ? 'Y' : '');
        await refreshHosts();
        await refresh();
        return <String, dynamic>{};
      default:
        throw const ContactRequestException('不支持的联系人操作');
    }
  }

  Future<Map<String, dynamic>> _connectionOptions(String peer) async => {
        'remember_password':
            await bind.mainGetPeerOption(id: peer, key: 'remember-password') !=
                'N',
        'has_password': await bind.mainPeerHasPassword(id: peer),
      };

  void recordConnectionAction(
      WorkspaceHost host, ContactConnectionAction action,
      {bool failed = false}) {
    _record(
        host.id,
        action.name,
        failed
            ? '${contactConnectionLabel(action)}窗口未能打开，请重试。'
            : '已发起${contactConnectionLabel(action)}；连接结果请查看对应窗口。',
        failed ? 'failed' : 'requested');
  }

  void recordAction(WorkspaceHost host, WorkspaceAction action,
      {bool failed = false}) {
    _record(
        host.id,
        action.name,
        failed
            ? '${workspaceActionLabel(action)}窗口未能打开，请重试。'
            : '已发起${workspaceActionLabel(action)}；连接结果请查看对应窗口。',
        failed ? 'failed' : 'requested');
  }

  Future<void> _record(String peer, String kind, String text, String status) async {
    final record = await bind.mainConversationAppend(
        peer: peer,
        entry: ConversationEntry(
            id: '',
            ts: 0,
            dir: 'local',
            kind: kind,
            text: text,
            items: const [],
            size: 0,
            status: status));
    if (_disposed) return;
    if (record.id.isEmpty) {
      _recordError = '操作记录未能保存，请检查本机配置目录。';
      notifyListeners();
    }
    refresh();
  }

  void _notifyPeer(String peer) {
    unawaited(ContactWorkspaceBridge.notifyChanged(peer, conversationWindowFor(peer)));
  }

  @override
  void dispose() {
    _disposed = true;
    _timer?.cancel();
    _history?.cancel();
    _coalesce?.cancel();
    if (QuickTransferManager.instance.onTransferChanged == _notifyPeer) {
      QuickTransferManager.instance.onTransferChanged = null;
    }
    if (ContactWorkspaceBridge.handler == handle) {
      ContactWorkspaceBridge.handler = null;
    }
    super.dispose();
  }
}
