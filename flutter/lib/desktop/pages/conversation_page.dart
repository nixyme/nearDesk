import 'dart:async';

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/main.dart' show kWindowId;
import 'package:flutter_hbb/models/quick_transfer_model.dart';
import 'package:get/get.dart';

import '../../generated_bridge.dart';
import '../widgets/tabbar_widget.dart' show startDragging;

/// The per-peer conversation window (task 19 B3, the DragTo model): one history with
/// everything ever sent to and received from this peer — text, files, folders — and one
/// composer that sends more of the same. Quick sends run on the hidden session owned by
/// [QuickTransferManager]; this window is a view over the shared history plus the composer.
///
/// v1 refreshes by polling the history store (1 s while visible). The store is local JSONL;
/// a push channel is polish, not a dependency.
class ConversationPage extends StatefulWidget {
  final String id;

  const ConversationPage({Key? key, required this.id}) : super(key: key);

  @override
  State<ConversationPage> createState() => _ConversationPageState();
}

class _ConversationPageState extends State<ConversationPage> {
  final _controller = TextEditingController();
  final _scrollController = ScrollController();
  List<ConversationEntry> _entries = [];
  Timer? _timer;

  String get peer => widget.id;

  @override
  void initState() {
    super.initState();
    _reload();
    _timer = Timer.periodic(const Duration(seconds: 1), (_) {
      if (mounted) _reload();
    });
  }

  @override
  void dispose() {
    _timer?.cancel();
    _controller.dispose();
    _scrollController.dispose();
    super.dispose();
  }

  void _reload() {
    final entries = bind.mainConversationLoad(peer: peer);
    if (!_sameEntries(entries)) {
      setState(() => _entries = entries);
      Future.delayed(Duration.zero, () {
        if (_scrollController.hasClients) {
          _scrollController.animateTo(
            _scrollController.position.maxScrollExtent,
            duration: const Duration(milliseconds: 200),
            curve: Curves.easeOut,
          );
        }
      });
    }
  }

  bool _sameEntries(List<ConversationEntry> other) {
    if (other.length != _entries.length) return false;
    for (var i = 0; i < other.length; i++) {
      if (other[i].id != _entries[i].id || other[i].status != _entries[i].status) {
        return false;
      }
    }
    return true;
  }

  Future<void> _sendText() async {
    final text = _controller.text.trim();
    if (text.isEmpty) return;
    _controller.clear();
    await QuickTransferManager.instance.sendText(peer, text);
    _reload();
  }

  Future<void> _attach() async {
    final result = await FilePicker.platform.pickFiles(allowMultiple: true);
    if (result == null) return;
    final paths = result.paths.whereType<String>().toList();
    if (paths.isEmpty) return;
    await QuickTransferManager.instance.sendPaths(peer, paths);
    _reload();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Scaffold(
      body: Column(
        children: [
          _header(theme),
          Expanded(
            child: ListView.builder(
              controller: _scrollController,
              padding: const EdgeInsets.symmetric(vertical: 8, horizontal: 12),
              itemCount: _entries.length,
              itemBuilder: (_, i) => _bubble(theme, _entries[i]),
            ),
          ),
          _composer(theme),
        ],
      ),
    );
  }

  Widget _header(ThemeData theme) {
    return GestureDetector(
      // The sub-window is frameless; the header is its drag surface, the way the tab
      // bar is for the other session windows.
      onPanStart: (_) => startDragging(false),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        decoration: BoxDecoration(
          color: theme.cardColor,
          border: Border(bottom: BorderSide(color: theme.dividerColor)),
        ),
        child: Row(
          children: [
            Icon(Icons.forum_outlined, size: 20, color: theme.colorScheme.primary),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                translate('Conversation') + ' · $peer',
                style: theme.textTheme.titleSmall,
                overflow: TextOverflow.ellipsis,
              ),
            ),
            IconButton(
              tooltip: translate('Clear history'),
              icon: const Icon(Icons.delete_sweep_outlined, size: 20),
              onPressed: () async {
                bind.mainConversationClear(peer: peer);
                _reload();
              },
            ),
            IconButton(
              tooltip: translate('Close'),
              icon: const Icon(Icons.close, size: 20),
              onPressed: () =>
                  WindowController.fromWindowId(kWindowId ?? 0).close(),
            ),
          ],
        ),
      ),
    );
  }

  Widget _bubble(ThemeData theme, ConversationEntry e) {
    final mine = e.dir == 'out';
    final colors = theme.colorScheme;
    final bubble = mine ? colors.primaryContainer : theme.cardColor;
    final radius = const BorderRadius.all(Radius.circular(12));
    final content = switch (e.kind) {
      'text' => Text(e.text, style: theme.textTheme.bodyMedium),
      'folder' => _itemRow(theme, Icons.folder_outlined, e),
      'screenshot' => _itemRow(theme, Icons.screenshot_monitor_outlined, e),
      _ => _itemRow(theme, Icons.description_outlined, e),
    };
    final row = Row(
      mainAxisAlignment:
          mine ? MainAxisAlignment.end : MainAxisAlignment.start,
      children: [
        Flexible(
          child: Container(
            margin: const EdgeInsets.symmetric(vertical: 4),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(color: bubble, borderRadius: radius),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                content,
                if (e.kind != 'text') ...[
                  const SizedBox(height: 4),
                  _statusChip(theme, e),
                ],
              ],
            ),
          ),
        ),
      ],
    );
    return row;
  }

  Widget _itemRow(ThemeData theme, IconData icon, ConversationEntry e) {
    final names = e.items.isEmpty ? [''] : e.items;
    final name = names.first.split('/').last;
    final more = names.length > 1 ? ' (+${names.length - 1})' : '';
    final size = e.size > 0 ? '  ${e.size ~/ 1024} KB' : '';
    return Row(mainAxisSize: MainAxisSize.min, children: [
      Icon(icon, size: 20, color: theme.colorScheme.primary),
      const SizedBox(width: 8),
      Flexible(
        child: Text(
          '$name$more$size',
          overflow: TextOverflow.ellipsis,
          style: theme.textTheme.bodyMedium,
        ),
      ),
    ]);
  }

  Widget _statusChip(ThemeData theme, ConversationEntry e) {
    final (label, color) = switch (e.status) {
      'sending' => ('…', theme.hintColor),
      'sent' => ('✓', Colors.green),
      'received' => (translate('Received'), Colors.green),
      'failed' => (translate('Failed'), Colors.red),
      'interrupted' => (translate('Interrupted'), Colors.orange),
      _ => (e.status, theme.hintColor),
    };
    return Text(label, style: theme.textTheme.bodySmall?.copyWith(color: color));
  }

  Widget _composer(ThemeData theme) {
    return Container(
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 12),
      decoration: BoxDecoration(
        color: theme.cardColor,
        border: Border(top: BorderSide(color: theme.dividerColor)),
      ),
      child: Row(
        children: [
          IconButton(
            tooltip: translate('Send files'),
            icon: Icon(Icons.attach_file, color: theme.colorScheme.primary),
            onPressed: _attach,
          ),
          Expanded(
            child: TextField(
              controller: _controller,
              minLines: 1,
              maxLines: 4,
              onSubmitted: (_) => _sendText(),
              decoration: InputDecoration(
                hintText: translate('Type a message'),
                isDense: true,
                border: OutlineInputBorder(
                  borderRadius: BorderRadius.circular(12),
                ),
              ),
            ),
          ),
          const SizedBox(width: 8),
          IconButton(
            tooltip: translate('Send'),
            icon: Icon(Icons.send, color: theme.colorScheme.primary),
            onPressed: _sendText,
          ),
        ],
      ),
    );
  }
}
