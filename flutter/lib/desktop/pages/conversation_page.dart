import 'dart:async';
import 'dart:io';
import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart' show kIsWeb;
import 'package:flutter/material.dart';
import 'package:window_manager/window_manager.dart';
import '../../common.dart' show readableFileSize;
import '../../common/desk_tokens.dart';
import '../../main.dart' show kWindowId;
import '../../models/contact_model.dart';
import '../../models/contact_ssh.dart';
import '../../models/contact_workspace_bridge.dart';
import '../../models/received_files.dart';
import '../../models/platform_model.dart' show bind;
import '../widgets/tabbar_widget.dart' show startDragging;
import 'contact_conversation_view.dart';
import 'contact_tools_panel.dart';
import 'contact_access_panel.dart';
import 'workspace_data.dart';
import 'workspace_files_panel.dart';

class ConversationPage extends StatefulWidget {
  final String id;
  final bool embedded;
  final WorkspaceHost? initialHost;
  const ConversationPage(
      {required this.id, this.embedded = false, this.initialHost, super.key});
  @override
  State<ConversationPage> createState() => _ConversationPageState();
}

class _ConversationPageState extends State<ConversationPage>
    with MultiWindowListener, WindowListener {
  late WorkspaceHost _host;
  List<ContactMessage> _entries = [];
  Timer? _timer;
  Timer? _receiveProgress;
  StreamSubscription<String>? _changes;
  StreamSubscription<FileSystemEvent>? _history;
  String? _historyPath, _checkedHistoryPath;
  bool _refreshAgain = false;
  bool _savingRead = false;
  Map<String, dynamic>? _pendingReadVersions;
  bool _loading = true,
      _polling = false,
      _focused = true,
      _sending = false,
      _muted = false;
  Map<String, dynamic>? _sshProfiles;
  bool _openingTerminal = false;
  String? _error, _pollError;
  WindowController get _window => WindowController.fromWindowId(kWindowId ?? 0);
  @override
  void initState() {
    super.initState();
    _host = widget.initialHost ?? WorkspaceHost(id: widget.id, name: widget.id);
    if (widget.embedded) {
      _focused = false;
      windowManager.addListener(this);
      windowManager.isFocused().then((focused) {
        if (mounted) _focused = focused;
      });
    } else {
      DesktopMultiWindow.setMethodHandler((call, from) async {
        if (from == 0 &&
            call.method == contactChangedMethod &&
            call.arguments == widget.id) {
          ContactWorkspaceBridge.notifyLocal(widget.id);
        }
        return null;
      });
      DesktopMultiWindow.addListener(this);
    }
    _changes = ContactWorkspaceBridge.changes
        .where((peer) => peer == widget.id)
        .listen((_) => _changed());
    _reload();
    _enableFallback();
  }

  void _enableFallback() {
    _timer ??= Timer.periodic(const Duration(seconds: 2), (_) => _reload());
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (widget.embedded && TickerMode.of(context) && !_loading) _changed();
  }

  @override
  void onWindowFocus() {
    _focused = true;
    _reload();
  }

  @override
  void onWindowBlur() {
    _focused = false;
  }

  @override
  void onWindowMinimize() {
    _focused = false;
  }

  @override
  void dispose() {
    _timer?.cancel();
    _receiveProgress?.cancel();
    _changes?.cancel();
    _history?.cancel();
    if (widget.embedded) {
      windowManager.removeListener(this);
    } else {
      DesktopMultiWindow.removeListener(this);
      DesktopMultiWindow.setMethodHandler(null);
    }
    super.dispose();
  }

  void _changed() {
    if (_polling) {
      _refreshAgain = true;
    } else if (mounted) {
      unawaited(_reload());
    }
  }

  void _watchHistory(String? file) {
    if (kIsWeb || _historyPath == file) return;
    _historyPath = null;
    _history?.cancel();
    if (file == null) {
      _enableFallback();
      return;
    }
    _historyPath = file;
    void lost() {
      if (!mounted || _historyPath != file) return;
      _historyPath = null;
      _checkedHistoryPath = null;
      _enableFallback();
    }

    try {
      // The connection manager writes incoming receipts in a separate process.
      _history = contactHistoryChanges(file).listen(
        (_) => _changed(),
        onError: (Object _) => lost(),
        onDone: lost,
        cancelOnError: true,
      );
      _timer?.cancel();
      _timer = null;
      // A receipt can land after the first snapshot was read but before the watch began.
      if (_checkedHistoryPath != file) {
        _checkedHistoryPath = file;
        _refreshAgain = true;
      }
    } on FileSystemException {
      lost();
    }
  }

  Future<void> _reload() async {
    if (_polling || !mounted) return;
    _polling = true;
    try {
      // The toolbar exposes terminal choices on the same page as the chat, so
      // every snapshot carries the peer's published terminal profiles.
      final response = await ContactWorkspaceBridge.request(
          'snapshot', widget.id, {'terminal': true});
      if (!mounted) return;
      final thread = Map<String, dynamic>.from(response['thread']);
      _watchHistory(thread['history_file'] as String?);
      // Only one snapshot is in flight. Paint its receipts even when another read is queued.
      final transfers = response['transfers'] as Map? ?? const {};
      final results = response['transfer_results'] as Map? ?? const {};
      final averages = response['transfer_averages'] as Map? ?? const {};
      final outgoingBytes = response['transfer_bytes'] as Map? ?? const {};
      final paused = response['transfer_paused'] as Map? ?? const {};
      final incomingBytes = thread['receiving_finished'] as Map? ?? const {};
      if ((thread['entries'] as List)
          .any((e) => e['dir'] == 'in' && e['status'] == 'receiving')) {
        _receiveProgress ??=
            Timer.periodic(const Duration(seconds: 1), (_) => _changed());
      } else {
        _receiveProgress?.cancel();
        _receiveProgress = null;
      }
      final incoming = (thread['receiving_bps'] as Map? ?? const {}).map(
          (id, speed) => MapEntry(
              id, '接收中 · ${readableFileSize((speed as num).toDouble())}/s'));
      setState(() {
        _host =
            contactHostFromJson(Map<String, dynamic>.from(response['host']));
        _entries = (thread['entries'] as List).map((e) {
          final id = e['id'];
          final received = e['dir'] == 'in';
          final sent = received ? null : outgoingBytes[id] as Map?;
          return ContactMessage.fromJson(Map<String, dynamic>.from(e),
              transferResult: results[id] as String?,
              averageLabel: averages[id] as String?,
              transferStatus:
                  (received ? incoming[id] : transfers[id]) as String?,
              finishedBytes:
                  (received ? incomingBytes[id] : sent?['finished']) as int?,
              totalBytes: sent?['total'] as int?,
              paused: !received && paused[id] == true);
        }).toList();
        _muted = thread['muted'] == true;
        if (response.containsKey('ssh_profiles')) {
          _sshProfiles =
              publishedSshProfiles(response['ssh_profiles'] as String?);
        }
        _loading = false;
        _pollError = null;
      });
      if (!_refreshAgain &&
          _focused &&
          (!widget.embedded || TickerMode.of(context)) &&
          (thread['unread'] as num) > 0) {
        unawaited(_markRead(Map<String, dynamic>.from(thread['versions'])));
      }
    } catch (error) {
      if (mounted) {
        setState(() {
          _pollError = error.toString();
          _loading = false;
        });
      }
    } finally {
      _polling = false;
      if (_refreshAgain && mounted) {
        _refreshAgain = false;
        unawaited(_reload());
      }
    }
  }

  Future<void> _markRead(Map<String, dynamic> versions) async {
    _pendingReadVersions = versions;
    if (_savingRead) return;
    _savingRead = true;
    final peer = widget.id;
    try {
      // Seen revisions must be written in order, even when a newer receipt is already visible.
      while (mounted && _pendingReadVersions != null) {
        final displayed = _pendingReadVersions!;
        _pendingReadVersions = null;
        try {
          await ContactWorkspaceBridge.request(
              'read', peer, {'versions': displayed});
        } catch (error) {
          if (mounted) setState(() => _pollError = error.toString());
        }
      }
    } finally {
      _savingRead = false;
    }
  }

  Future<void> _act(String action,
      [Map<String, dynamic> values = const {}]) async {
    if (mounted) setState(() => _error = null);
    try {
      await ContactWorkspaceBridge.request(action, widget.id, values);
      await _reload();
    } catch (error) {
      if (mounted) setState(() => _error = error.toString());
      rethrow;
    }
  }

  Future<void> _send(String text, {bool markdown = false}) async {
    setState(() => _sending = true);
    try {
      await _act('send-text', {'text': text, 'markdown': markdown});
    } finally {
      if (mounted) setState(() => _sending = false);
    }
  }

  Future<void> _files({bool folder = false}) async {
    try {
      final paths = <String>[];
      if (folder) {
        final result = await FilePicker.platform.getDirectoryPath();
        if (result != null) paths.add(result);
      } else {
        final result = await FilePicker.platform.pickFiles(allowMultiple: true);
        if (result != null) paths.addAll(result.paths.whereType<String>());
      }
      if (paths.isNotEmpty && mounted) {
        await _act('send-files', {'paths': paths});
      }
    } catch (error) {
      if (mounted) setState(() => _error = error.toString());
    }
  }

  Future<void> _image(bool screenshot) async {
    String? draft;
    try {
      final path =
          await bind.mainConversationImageDraft(screenshot: screenshot);
      draft = path;
      if (!mounted) return;
      final approved = await showDialog<bool>(
          context: context,
          builder: (dialog) => AlertDialog(
                  title: Text('将图片发送给 ${_host.name}'),
                  content: ConstrainedBox(
                      constraints:
                          const BoxConstraints(maxWidth: 560, maxHeight: 360),
                      child: Image.file(File(path),
                          cacheWidth: 900, fit: BoxFit.contain)),
                  actions: [
                    TextButton(
                        onPressed: () => Navigator.pop(dialog, false),
                        child: const Text('取消')),
                    FilledButton(
                        onPressed: () => Navigator.pop(dialog, true),
                        child: const Text('发送图片')),
                  ]));
      if (approved != true || !mounted) return;
      await ContactWorkspaceBridge.request('send-files', widget.id, {
        'paths': [path],
        'image_draft': true
      });
      draft =
          null; // The transfer owner now removes it on completion or cancellation.
      _changed();
    } catch (error) {
      if (mounted) setState(() => _error = '图片发送失败：$error');
    } finally {
      if (draft != null) {
        try {
          await bind.mainConversationDiscardImage(path: draft);
        } catch (error) {
          debugPrint('无法移除图片草稿：$error');
        }
      }
    }
  }

  Future<void> _drop(List<String> paths) =>
      _act('send-files', {'paths': paths});

  void _open(WorkspaceAction action) {
    _act('open', {'mode': action.name}).catchError((_) {});
  }

  Future<void> _terminal(String target) async {
    if (_openingTerminal) return;
    setState(() {
      _openingTerminal = true;
      _error = null;
    });
    try {
      await ContactWorkspaceBridge.request('ssh-authorize', widget.id);
      if (!mounted) return;
      if (target == 'list-profiles') {
        final profiles = await refreshContactTerminals(widget.id);
        if (mounted) setState(() => _sshProfiles = profiles);
      } else {
        await launchContactSsh(widget.id, target, 'auto',
            stillOpen: () => mounted);
      }
      if (mounted) await _reload();
    } catch (error) {
      if (mounted) setState(() => _error = '${_host.name} · 远程终端：$error');
    } finally {
      if (mounted) setState(() => _openingTerminal = false);
    }
  }

  Future<void> _openReceived() async {
    try {
      await openReceivedFilesDirectory();
    } catch (error) {
      if (mounted) setState(() => _error = error.toString());
    }
  }

  Future<void> _openAttachmentFolder(String entryId) async {
    try {
      final folder = await conversationAttachmentFolder(widget.id, entryId);
      await openWorkspaceDirectory(folder);
    } catch (error) {
      if (mounted) setState(() => _error = '无法打开接收文件夹：$error');
    }
  }

  Future<ContactConnectionPreferences> _preferences(String action,
      [Map<String, dynamic> values = const {}]) async {
    final result =
        await ContactWorkspaceBridge.request(action, widget.id, values);
    return ContactConnectionPreferences.fromJson(result);
  }

  @override
  Widget build(BuildContext context) => ContactConversationView(
        host: _host,
        embedded: widget.embedded,
        entries: _entries,
        error: _error ?? _pollError,
        loading: _loading,
        sending: _sending,
        onSend: _send,
        onSendMarkdown: (text) => _send(text, markdown: true),
        onImage: _image,
        onAttachFiles: () => _files(),
        onAttachFolder: () => _files(folder: true),
        onOpenReceived: _openReceived,
        onOpenAttachmentFolder: _openAttachmentFolder,
        onVerify: () => _act('ssh-verify').catchError((_) {}),
        onOpenTerminal: _terminal,
        openingTerminal: _openingTerminal,
        sshProfiles: _sshProfiles,
        onAccess: () => showContactAccessDialog(context, _host),
        onOpen: _open,
        onOpenSsh: () => _act('open-ssh').catchError((_) {}),
        onDrop: _drop,
        onTransferControl: (action, entry) =>
            _act(action, {'entry': entry}).catchError((_) {}),
        onClose: () => _window.close(),
        onMinimize: () => _window.minimize(),
        onMaximize: () async {
          if (await _window.isMaximized()) {
            await _window.unmaximize();
          } else {
            await _window.maximize();
          }
        },
        onDrag: (_) => startDragging(false),
        sharedBuilder: (_) =>
            WorkspaceFilesPanel(hosts: [_host], showDropGuide: false),
        hardwareBuilder: (_) =>
            ContactHardwarePanel(host: _host, onOpen: _open),
        connectionBuilder: (_) => ContactConnectionPanel(
            key: ValueKey('connection-${widget.id}'),
            host: _host,
            onExtra: (action) => _act('open-connection', {'mode': action.name})
                .catchError((_) {}),
            load: () => _preferences('connection-options'),
            remember: (value) =>
                _preferences('remember-password', {'remember': value}),
            forget: () => _preferences('forget-password')),
        settingsBuilder: (_) => _ContactSettings(
            host: _host,
            muted: _muted,
            save: (alias, muted) =>
                _act('save-contact', {'alias': alias, 'muted': muted})),
      );
}

class _ContactSettings extends StatefulWidget {
  final WorkspaceHost host;
  final bool muted;
  final Future<void> Function(String, bool) save;
  const _ContactSettings(
      {required this.host, required this.muted, required this.save});
  @override
  State<_ContactSettings> createState() => _ContactSettingsState();
}

class _ContactSettingsState extends State<_ContactSettings> {
  late final TextEditingController _alias;
  late bool _muted;
  bool _saving = false;
  String? _result;
  @override
  void initState() {
    super.initState();
    _alias = TextEditingController(text: widget.host.name);
    _muted = widget.muted;
  }

  @override
  void dispose() {
    _alias.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Text('联系人设置',
          style: TextStyle(
              color: p.text, fontSize: 18, fontWeight: FontWeight.w600)),
      const SizedBox(height: 20),
      TextField(
          controller: _alias,
          maxLength: 128,
          decoration: const InputDecoration(labelText: '备注名称')),
      SwitchListTile.adaptive(
          contentPadding: EdgeInsets.zero,
          title: const Text('显示头像事件提示', style: TextStyle(fontSize: 13)),
          subtitle:
              const Text('新消息、文件与需要处理的主机事件', style: TextStyle(fontSize: 11)),
          value: !_muted,
          onChanged: (value) => setState(() => _muted = !value)),
      const SizedBox(height: 12),
      Align(
          alignment: Alignment.centerLeft,
          child: FilledButton(
              onPressed: _saving
                  ? null
                  : () async {
                      setState(() => _saving = true);
                      try {
                        await widget.save(_alias.text.trim(), _muted);
                        if (mounted) setState(() => _result = '已保存');
                      } catch (error) {
                        if (mounted) setState(() => _result = error.toString());
                      } finally {
                        if (mounted) setState(() => _saving = false);
                      }
                    },
              child: Text(_saving ? '保存中…' : '保存设置'))),
      if (_result != null)
        Padding(
            padding: const EdgeInsets.only(top: 10),
            child:
                Text(_result!, style: TextStyle(color: p.muted, fontSize: 12))),
      const SizedBox(height: 26),
      Divider(color: p.border),
      const SizedBox(height: 18),
      SelectableText(
          '连接码  ${widget.host.id}\n计算机  ${widget.host.hostname}\nIP  ${widget.host.addresses}',
          style: DeskTokens.mono.copyWith(color: p.muted, height: 1.9)),
    ]);
  }
}
