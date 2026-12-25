import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../desktop/pages/contact_pair_dialog.dart' show ContactCredentials;
import '../../desktop/pages/workspace_data.dart' show WorkspaceHost, contactConnectionCode;
import '../../models/peer_model.dart' show Peer;

const _channel = MethodChannel('neardesk/saved-connections');
final appleConnections = AppleConnectionStore();

// Only metadata belongs in the device lists. Read the secret at connection time.
class AppleConnectionStore extends ValueNotifier<Map<String, String>> {
  AppleConnectionStore() : super(const {});

  int _revision = 0;

  Future<void> refresh(String localId) async {
    final revision = ++_revision;
    try {
      final rows = await _channel.invokeListMethod<Map>('list') ?? [];
      if (revision != _revision) return;
      final labels = <String, String>{};
      for (final row in rows) {
        final id = row['id'] as String;
        if (id != localId && contactConnectionCode(id) == id) {
          labels[id] = row['label'] as String? ?? '';
        }
      }
      if (!mapEquals(value, labels)) value = labels;
    } on PlatformException catch (e) {
      // A locked keychain must not discard the last visible records.
      debugPrint('Saved connection metadata unavailable (${e.code})');
    } on MissingPluginException {
      debugPrint('Saved connections unavailable in this window');
    }
  }

  // Keychain entries are display rows, not evidence of a verified peer.
  List<WorkspaceHost> mergeHosts(List<WorkspaceHost> hosts, String local) {
    if (value.isEmpty) return hosts;
    final rows = {for (final host in hosts) host.id: host};
    for (final entry in value.entries) {
      final id = entry.key;
      if (id == local) continue;
      final host = rows[id];
      rows[id] = WorkspaceHost(
          id: id,
          name: entry.value.isEmpty ? host?.name ?? id : entry.value,
          hostname: host?.hostname ?? '',
          addresses: host?.addresses ?? '',
          platform: host?.platform ?? '',
          online: host?.online,
          favorite: host?.favorite ?? false,
          standbyTransport: host?.standbyTransport ?? '',
          requiresVerification: host?.requiresVerification ?? true,
          hasSavedConnection: true);
    }
    return rows.values.toList();
  }

  List<Peer> mergeRecent(List<Peer> recent) {
    final saved = value;
    if (saved.isEmpty) return recent;
    final rows = {for (final peer in recent) peer.id: peer};
    final savedOnly = <Peer>[];
    for (final entry in saved.entries) {
      final peer = rows[entry.key];
      if (peer == null) {
        savedOnly.add(Peer.fromJson({'id': entry.key, 'alias': entry.value}));
      } else if (entry.value.isNotEmpty) {
        rows[entry.key] = Peer.copy(peer)..alias = entry.value;
      }
    }
    return [...savedOnly, ...rows.values];
  }

  Future<ContactCredentials> read(String id) async {
    final secret = await _channel.invokeMethod<String>('read', {'id': id});
    if (secret == null || secret.isEmpty) {
      throw PlatformException(code: 'empty', message: '未读取到密码，请编辑连接后重试。');
    }
    return ContactCredentials(id, secret);
  }

  Future<void> save(String id, String label, String secret,
      {required bool editing}) async {
    await _channel.invokeMethod<void>(editing ? 'update' : 'add', {
      'id': id,
      'label': label,
      if (secret.isNotEmpty) 'secret': secret,
    });
    ++_revision;
    value = {...value, id: label};
  }

  Future<void> remove(String id) async {
    await _channel.invokeMethod<void>('delete', {'id': id});
    ++_revision;
    value = {...value}..remove(id);
  }
}

class AppleConnections extends StatefulWidget {
  const AppleConnections({
    super.key,
    required this.localId,
    this.initialId = '',
    this.targetName,
    this.allowPrompt = false,
    this.onSaved,
  });

  final String localId, initialId;
  final String? targetName;
  final bool allowPrompt;
  final ValueChanged<String>? onSaved;

  @override
  State<AppleConnections> createState() => _AppleConnectionsState();
}

class _AppleConnectionsState extends State<AppleConnections> {
  final _id = TextEditingController();
  final _secret = TextEditingController();
  final _label = TextEditingController();
  bool _save = false, _busy = false;
  String? _editingId, _matchedCode, _error;
  String _originalLabel = '';

  bool get _editing => _editingId != null;

  @override
  void initState() {
    super.initState();
    _id.text = widget.initialId;
    _match();
  }

  void _match() {
    final id = contactConnectionCode(_id.text);
    _matchedCode = id;
    final label = appleConnections.value[id];
    _editingId = label == null ? null : id;
    _originalLabel = label ?? '';
    _label.text = _originalLabel;
    _error = null;
  }

  @override
  void dispose() {
    _id.dispose();
    _secret.dispose();
    _label.dispose();
    super.dispose();
  }

  Future<void> _run(Future<void> Function() action) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await action();
    } on PlatformException catch (e) {
      if (e.code == '-25299' || e.code == '-25300') {
        await appleConnections.refresh(widget.localId);
        if (!mounted) return;
        final typedLabel = _label.text;
        _match();
        if (typedLabel.isNotEmpty) _label.text = typedLabel;
      }
      if (mounted) setState(() => _error = e.message ?? '无法访问钥匙串。');
    } catch (_) {
      if (mounted) setState(() => _error = '无法访问已保存连接，请检查应用签名。');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  void _submit({bool onlySave = false}) => _run(() async {
        final id = contactConnectionCode(_id.text);
        if (id == null || id == widget.localId) {
          setState(() => _error = id == null ? '请输入有效的连接码或 IP 地址。' : '不能连接本机。');
          return;
        }
        final secret = _secret.text;
        if (secret.isEmpty && !_editing && (_save || !widget.allowPrompt)) {
          setState(() => _error = '请输入对方密码。');
          return;
        }
        if (_save || _editing) {
          final label = _label.text.trim();
          if (!_editing || secret.isNotEmpty || label != _originalLabel) {
            await appleConnections.save(id, label, secret, editing: _editing);
            if (!mounted) return;
            widget.onSaved?.call(id);
          }
          if (onlySave) {
            Navigator.pop(context);
            return;
          }
          if (secret.isEmpty) {
            final entry = await appleConnections.read(id);
            if (mounted) Navigator.pop(context, entry);
            return;
          }
        }
        if (mounted) Navigator.pop(context, ContactCredentials(id, secret));
      });

  Future<void> _delete() async {
    final id = _editingId!;
    final yes = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
              title: const Text('删除保存的连接？'),
              content: Text(
                  '将从钥匙串和同步设备删除「${_originalLabel.isEmpty ? id : _originalLabel}」的编号、备注和密码。原有联系人和历史记录会保留。'),
              actions: [
                TextButton(
                    onPressed: () => Navigator.pop(ctx),
                    child: const Text('取消')),
                FilledButton(
                    onPressed: () => Navigator.pop(ctx, true),
                    child: const Text('删除')),
              ],
            ));
    if (yes != true || !mounted) return;
    await _run(() async {
      await appleConnections.remove(id);
      if (mounted) Navigator.pop(context);
    });
  }

  @override
  Widget build(BuildContext context) {
    final small = Theme.of(context).textTheme.bodySmall;
    final saving = _editing || _save;
    return AlertDialog(
      scrollable: true,
      insetPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 20),
      title: Row(children: [
        Expanded(child: Text(_editing ? '编辑连接' : '新建连接')),
        if (_editing)
          IconButton(
              tooltip: '删除保存的连接',
              onPressed: _busy ? null : _delete,
              icon: const Icon(Icons.delete_outline)),
      ]),
      content: SizedBox(
          width: 400,
          child: AbsorbPointer(
              absorbing: _busy,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (widget.targetName != null &&
                      !_editing &&
                      _id.text == widget.initialId)
                    Text(widget.targetName!),
                  TextField(
                      controller: _id,
                      readOnly: _editing && widget.initialId == _editingId,
                      autocorrect: false,
                      enableSuggestions: false,
                      textInputAction: TextInputAction.next,
                      onChanged: (_) => setState(() {
                            if (_matchedCode != null &&
                                contactConnectionCode(_id.text) == _matchedCode) {
                              return;
                            }
                            _secret.clear();
                            _match();
                          }),
                      decoration:
                          const InputDecoration(labelText: '对方连接码或 IP 地址')),
                  const SizedBox(height: 12),
                  TextField(
                      controller: _secret,
                      obscureText: true,
                      enableSuggestions: false,
                      enableIMEPersonalizedLearning: false,
                      autocorrect: false,
                      decoration: InputDecoration(
                          labelText: _editing
                              ? '新密码（留空保留原密码）'
                              : widget.allowPrompt && !_save
                                  ? '对方密码（可在连接时输入）'
                                  : '对方密码'),
                      onSubmitted: (_) => _submit()),
                  if (!_editing)
                    CheckboxListTile(
                        contentPadding: EdgeInsets.zero,
                        controlAffinity: ListTileControlAffinity.leading,
                        title: const Text('保存连接'),
                        value: _save,
                        onChanged: (v) => setState(() => _save = v ?? false)),
                  if (saving) ...[
                    if (_editing) const SizedBox(height: 12),
                    TextField(
                        controller: _label,
                        maxLength: 64,
                        decoration:
                            const InputDecoration(labelText: '设备备注（选填）')),
                    Text('保存在 Apple 钥匙串，连接失败也会保留。开启 iCloud「密码与钥匙串」可跨设备同步。',
                        style: small),
                  ] else
                    Text('仅在验证成功后按原有规则记录联系人。', style: small),
                  if (_busy) const LinearProgressIndicator(),
                  if (_error != null)
                    Text(_error!,
                        style: TextStyle(
                            color: Theme.of(context).colorScheme.error)),
                ],
              ))),
      actions: [
        TextButton(
            onPressed: _busy ? null : () => Navigator.pop(context),
            child: const Text('关闭')),
        if (saving)
          TextButton(
              onPressed: _busy ? null : () => _submit(onlySave: true),
              child: Text(_editing ? '保存修改' : '仅保存')),
        FilledButton(
            onPressed: _busy ? null : () => _submit(),
            child: Text(saving ? '保存并连接' : '连接')),
      ],
    );
  }
}
