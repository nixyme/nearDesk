import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:uuid/uuid.dart';
import '../../models/platform_model.dart';
import 'workspace_data.dart';

class _Log {
  final String id;
  int out = 0, err = 0;
  String text = '', state = '';
  _Log(this.id);
}

class ContactDevices extends StatefulWidget {
  final WorkspaceHost host;
  const ContactDevices({super.key, required this.host});
  @override
  State<ContactDevices> createState() => _ContactDevicesState();
}

class _ContactDevicesState extends State<ContactDevices> {
  static final _logs = <String, _Log>{};
  final _errors = <String, String>{};
  List<Map> _ports = [], _devices = [], _sessions = [];
  Timer? _timer;
  bool _loading = false, _polling = false, _acting = false;
  _Log? get log => _logs[widget.host.id];

  Future<Map> call(String tool, [Map args = const {}]) async {
    final raw = await bind.mainGetCommon(key: 'neardesk-workbench:${jsonEncode([widget.host.id,tool,args])}');
    final data = jsonDecode(raw) as Map;
    if (data.containsKey('error') && data['error'] != null) throw StateError('${data['error']}');
    return data;
  }

  @override
  void initState() {
    super.initState();
    refresh();
    _timer = Timer.periodic(const Duration(seconds: 2), (_) => poll());
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Future<void> refresh() async {
    if (_loading) return;
    setState(() => _loading = true);
    Future<void> read(String tool, void Function(Map) apply) async {
      try {
        final result = await call(tool);
        if (mounted) setState(() { apply(result); _errors.remove(tool); });
      } catch (e) {
        if (mounted) setState(() => _errors[tool] = e.toString());
      }
    }
    await read('fleet_capabilities', (data) {
      _sessions = List<Map>.from(data['runtime']?['caller_sessions'] ?? []);
    });
    if (!mounted) return;
    await read('fleet_resources', (data) {
      _ports = [for (final project in data['projects'] ?? [])
        for (final port in project['serial'] ?? []) {...port as Map, 'project': project['name']}];
    });
    if (!mounted) return;
    await read('fleet_devices', (data) {
      _devices = [for (final type in ['serial','usb','wsl_serial'])
        for (final device in data[type] ?? []) {...device as Map, 'type':type}];
    });
    if (mounted) setState(() => _loading = false);
  }

  void select(String id) {
    if (log?.id != id) {
      if (_logs.length >= 32) _logs.remove(_logs.keys.first);
      setState(() => _logs[widget.host.id] = _Log(id));
    }
    poll();
  }

  Future<void> poll() async {
    final view = log;
    if (view == null || _polling) return;
    _polling = true;
    try {
      final data = await call('fleet_session_poll', {'request_id':view.id,
        'stdout_offset':view.out, 'stderr_offset':view.err, 'max_bytes':8192});
      if (!mounted || view != log) return;
      setState(() {
        for (final name in ['stdout','stderr']) {
          final chunk = data[name] as Map;
          final next = chunk['next_offset'] as int;
          if (name == 'stdout') { view.out = next; } else { view.err = next; }
          view.text += chunk['text'] as String? ?? '';
        }
        if (view.text.length > 32768) view.text = view.text.substring(view.text.length - 32768);
        view.state = data['state'] as String? ?? '';
        _errors.remove('log');
      });
    } catch (e) {
      if (mounted && view == log) setState(() => _errors['log'] = e.toString());
    } finally { _polling = false; }
  }

  Future<void> act(String tool, Map args) async {
    if (_acting) return;
    setState(() => _acting = true);
    try {
      await call(tool, args);
      if (mounted) { _errors.remove('action'); await poll(); await refresh(); }
    } catch (e) {
      if (mounted) setState(() => _errors['action'] = e.toString());
    } finally { if (mounted) setState(() => _acting = false); }
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Row(children: [
      Expanded(child: Text('${widget.host.name} · 设备与日志', overflow: TextOverflow.ellipsis)),
      IconButton(tooltip: '刷新', icon: const Icon(Icons.refresh), onPressed: _loading ? null : refresh),
    ]),
    content: SizedBox(width: 640, height: 440, child: ListView(children: [
      if (_loading) const LinearProgressIndicator(),
      for (final error in _errors.values.toSet()) SelectableText(error),
      for (final session in _sessions)
        ListTile(leading: const Icon(Icons.subject_outlined), title: Text('${session['target'] ?? session['kind']}'),
          subtitle: Text('${session['request_id']} · ${session['state']}'),
          onTap: () => select(session['request_id'] as String)),
      for (final port in _ports)
        ListTile(leading: const Icon(Icons.cable), title: Text('${port['name']} · ${port['port']}'),
          subtitle: Text('${port['project']} · ${port['lock_state']}'),
          trailing: IconButton(tooltip:'查看串口日志', icon:const Icon(Icons.play_arrow),
            onPressed: _acting || port['lock_state'] != 'free' ? null : () {
              final id = const Uuid().v4();
              setState(() => _logs[widget.host.id] = _Log(id));
              act('fleet_serial_open', {'project':port['project'],'target':port['name'],'request_id':id,
                'duration_ms':port['max_duration_ms'] ?? 60000});
            })),
      if (log != null) ...[
        ListTile(title: SelectableText(log!.id), subtitle: Text(log!.state),
          trailing: IconButton(tooltip:'停止此任务', icon: const Icon(Icons.stop_circle_outlined),
            onPressed: _acting || !['running','accepted'].contains(log!.state) ? null :
              () => act('fleet_session_stop', {'request_id':log!.id}))),
        SelectableText(log!.text, style: const TextStyle(fontFamily:'monospace', fontSize:12)),
      ],
      for (final d in _devices)
        ListTile(dense: true, leading: const Icon(Icons.usb),
          title: Text('${d['Name'] ?? d['name'] ?? d['product'] ?? d['port'] ?? d['path'] ?? 'USB'}'),
          subtitle: SelectableText('${d['environment'] ?? widget.host.platform} · ${d['stable_id'] ?? d['PNPDeviceID'] ?? d['DeviceID'] ?? d['port'] ?? ''}')),
      if (!_loading && _errors.isEmpty && _devices.isEmpty && _sessions.isEmpty && _ports.isEmpty)
        const Text('当前没有可用设备或运行中的任务。'),
    ])),
    actions:[TextButton(onPressed: () => Navigator.of(context).pop(), child: const Text('关闭'))],
  );
}
