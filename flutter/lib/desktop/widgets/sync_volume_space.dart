import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart' show readableFileSize;
import 'package:flutter_hbb/models/platform_model.dart' show bind;

Future<String> _readVolume(String root) =>
    bind.mainGetCommon(key: 'sync-volume-space:$root');

class SyncVolumeSpace extends StatefulWidget {
  const SyncVolumeSpace({
    required this.root,
    this.readVolume = _readVolume,
    this.inline = false,
    super.key,
  });

  final String root;
  final Future<String> Function(String root) readVolume;
  final bool inline;

  @override
  State<SyncVolumeSpace> createState() => _SyncVolumeSpaceState();
}

class _SyncVolumeSpaceState extends State<SyncVolumeSpace> {
  Timer? _refresh;
  int _generation = 0;
  String? _label;

  @override
  void initState() {
    super.initState();
    _read(++_generation);
  }

  @override
  void didUpdateWidget(SyncVolumeSpace oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.root != widget.root) {
      _refresh?.cancel();
      _label = null;
      _read(++_generation);
    }
  }

  Future<void> _read(int generation) async {
    var label = '本机磁盘空间暂不可用';
    try {
      final raw = await widget.readVolume(widget.root);
      if (raw.isNotEmpty) {
        final data = jsonDecode(raw);
        if (data case {'available': int available, 'total': int total}
            when total > 0 && available >= 0 && available <= total) {
          label = '本机磁盘可用 ${readableFileSize(available.toDouble())}，'
              '共 ${readableFileSize(total.toDouble())}';
        }
      }
    } catch (_) {
      // A disconnected volume or an unavailable bridge has no capacity to show.
    }
    if (!mounted || generation != _generation) return;
    if (_label != label) setState(() => _label = label);
    _refresh = Timer(const Duration(minutes: 1), () => _read(generation));
  }

  @override
  void dispose() {
    _refresh?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final label = _label;
    if (label == null) return const SizedBox.shrink();
    final style = Theme.of(context).textTheme.bodySmall?.copyWith(fontSize: 11.5);
    if (widget.inline) {
      return Row(mainAxisSize: MainAxisSize.min, children: [
        Text('·', style: style),
        const SizedBox(width: 6),
        Flexible(child: Text(label, style: style)),
      ]);
    }
    return Padding(
      padding: const EdgeInsets.only(top: 4),
      child: Text(label, style: Theme.of(context).textTheme.bodySmall),
    );
  }
}
