import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/platform_model.dart';

/// Polling is confined to the settings card's lifetime; the Rust worker owns updates.
class AutomaticUpdates extends StatefulWidget {
  const AutomaticUpdates({super.key});

  @override
  State<AutomaticUpdates> createState() => _AutomaticUpdatesState();
}

class _AutomaticUpdatesState extends State<AutomaticUpdates> {
  Timer? _timer;
  String _lastStatus = '';
  Map<String, dynamic> _status = {};
  bool _requesting = false;

  @override
  void initState() {
    super.initState();
    _refresh();
    _timer = Timer.periodic(const Duration(seconds: 2), (_) => _refresh());
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  void _refresh() {
    final raw = bind.mainUpdateStatus();
    if (!mounted || raw == _lastStatus) return;
    final status = jsonDecode(raw) as Map<String, dynamic>;
    setState(() {
      _lastStatus = raw;
      _status = status;
    });
  }

  Future<void> _request(Future<void> Function() action) async {
    setState(() => _requesting = true);
    try {
      await action();
    } finally {
      if (mounted) {
        setState(() => _requesting = false);
        _refresh();
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final state = _status['state'] as String? ?? 'idle';
    if (state == 'unsupported') return const SizedBox.shrink();
    final target = _status['target_version'] as String?;
    final installed = _status['host_version'] as String?;
    final running = _status['component_version'] as String?;
    final busy = _requesting ||
        state == 'applying' ||
        state == 'queued' ||
        state == 'rolling-back' ||
        state == 'waiting-idle';
    final checking = state == 'checking' || state == 'downloading';
    final label = switch (state) {
      'checking' => translate('Waiting'),
      'waiting-idle' => translate('Will update when idle'),
      'queued' => translate('Queued for installation'),
      'applying' => translate('Installing update'),
      'rolling-back' => translate('Waiting'),
      'downloading' =>
        translate('Downloading {}').replaceAll('{}', target ?? ''),
      'applied' => translate('Finished'),
      'ready' => translate('Update downloaded'),
      'staged-unsupported' || 'unconfigured' => translate('Unsupported'),
      'rolled-back' => translate('Finished'),
      'action-error' || 'deferred' => translate('Retry'),
      _ => translate('Ready'),
    };
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      SwitchListTile.adaptive(
        contentPadding: EdgeInsets.zero,
        title: Text(translate('Automatically download updates')),
        subtitle: Text(translate('Install downloaded updates immediately. Active NearDesk connections will close.').replaceAll('NearDesk', appDisplayName)),
        value: _status['enabled'] == true,
        onChanged: (value) async {
          await bind.mainUpdateSetEnabled(enabled: value);
          _refresh();
        },
      ),
      Row(children: [
        Expanded(
          child: Tooltip(
            message: _status['error'] as String? ?? '',
            child: Text('${translate('Status')}: $label'
                '${target == null ? '' : ' ($target)'}'),
          ),
        ),
        TextButton(
          onPressed: busy || checking
              ? null
              : () => _request(() => bind.mainUpdateCheckNow()),
          child: Text(translate('Check for updates')),
        ),
      ]),
      Wrap(spacing: 8, runSpacing: 8, children: [
        InstallDownloadedUpdateButton(
          status: _status,
          label: translate('Install latest version'),
          submitting: _requesting,
          onInstall: (digest) => _request(() => bind.mainUpdateApply(digest: digest)),
        ),
        TextButton(
          onPressed: busy || _status['can_rollback'] != true
              ? null
              : () => _request(() => bind.mainUpdateRollback(
                    digest: _status['running_digest'] as String,
                  )),
          child: Text(translate('Roll back to previous version')),
        ),
      ]),
      if (installed != null)
        Text('${translate('Installed version')}: $installed'),
      if (_status['downloaded_version'] != null)
        Text(
            '${translate('Downloaded version')}: ${_status['downloaded_version']}'),
      if (running != null)
        Text('${translate('Active component version')}: $running'),
      if (_status['can_rollback'] == true)
        Text(
            '${translate('Previous version')}: ${_status['previous_version'] ?? translate('Built-in version')}'),
      if (_status['action_error'] != null)
        Text(_status['action_error'] as String,
            style: TextStyle(color: Theme.of(context).colorScheme.error)),
      const SizedBox(height: 8),
    ]);
  }
}

class InstallDownloadedUpdateButton extends StatelessWidget {
  const InstallDownloadedUpdateButton({
    super.key,
    required this.status,
    required this.label,
    required this.submitting,
    required this.onInstall,
  });

  final Map<String, dynamic> status;
  final String label;
  final bool submitting;
  final ValueChanged<String> onInstall;

  @override
  Widget build(BuildContext context) {
    final digest = status['downloaded_digest'];
    if (status['can_update'] != true || digest is! String || digest.isEmpty ||
        digest == status['running_digest'] ||
        status['state'] == 'applying' || status['state'] == 'rolling-back') {
      return const SizedBox.shrink();
    }
    return ElevatedButton(
      onPressed: submitting ? null : () => onInstall(digest),
      child: Text(label),
    );
  }
}
