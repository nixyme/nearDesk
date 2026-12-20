import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/desktop/pages/workspace_view.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge.dart' show FfiException;

/// Polling is confined to the settings card's lifetime; the Rust worker owns updates.
class AutomaticUpdates extends StatefulWidget {
  const AutomaticUpdates({super.key, this.wrapper}) : _restartButton = false;
  const AutomaticUpdates.restartButton({super.key})
      : wrapper = null,
        _restartButton = true;

  final bool _restartButton;
  final Widget Function(Widget child)? wrapper;

  @override
  State<AutomaticUpdates> createState() => _AutomaticUpdatesState();
}

class _AutomaticUpdatesState extends State<AutomaticUpdates> {
  // Moving between the two footers mounts the new listener before the old
  // one is disposed. Each instance must unregister only its own subscription.
  static int _nextListener = 0;
  late final _listener = 'workspace-restart-update-${_nextListener++}';
  Timer? _timer;
  String _lastStatus = '';
  Map<String, dynamic> _status = {};
  bool _requesting = false;
  bool _reading = false;
  String? _installDigest;
  String? _installNotice;
  bool _installFailed = false;
  String? _acceptedDigest;

  @override
  void initState() {
    super.initState();
    if (widget._restartButton) {
      platformFFI.registerEventHandler('auto_update', _listener, (event) async {
        final status = event['status'];
        if (status is String) _receive(status);
      });
    } else {
      _timer = Timer.periodic(const Duration(seconds: 2), (_) => _refresh());
    }
    _refresh();
  }

  @override
  void dispose() {
    if (widget._restartButton) {
      platformFFI.unregisterEventHandler('auto_update', _listener);
    }
    _timer?.cancel();
    super.dispose();
  }

  Future<void> _refresh() async {
    if (_reading) return;
    _reading = true;
    try {
      final before = _lastStatus;
      final raw = await bind.mainUpdateStatus();
      // A pushed service event may be newer than this startup snapshot.
      if (_lastStatus == before) _receive(raw);
    } finally {
      _reading = false;
    }
  }

  void _receive(String raw) {
    if (!mounted || raw == _lastStatus) return;
    final status = jsonDecode(raw) as Map<String, dynamic>;
    final acceptedDigest = _acceptedDigest;
    final downloadedDigest = status['downloaded_digest'];
    final state = status['state'];
    final acceptedStillActive = acceptedDigest != null &&
        downloadedDigest == acceptedDigest &&
        state != 'action-error' &&
        state != 'deferred' &&
        !(state == 'applied' && status['running_digest'] == acceptedDigest) &&
        !(state == 'rolled-back' && status['running_digest'] != acceptedDigest);
    setState(() {
      if (!_requesting && !_installFailed && _status['state'] != status['state'] &&
          const {'waiting-idle', 'queued', 'action-error'}.contains(status['state'])) {
        _installNotice = null;
      }
      if (acceptedDigest != null && !acceptedStillActive) {
        _acceptedDigest = null;
      }
      _lastStatus = raw;
      _status = status;
    });
  }

  Future<void> _request(Future<void> Function() action) async {
    if (_requesting) return;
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

  Future<void> _install(String digest) => _request(() async {
    final version = _status['downloaded_version'];
    final target = version is String ? ' ($version)' : '';
    setState(() {
      _installDigest = digest;
      _acceptedDigest = digest;
      _installNotice = translate('Installing update');
      _installFailed = false;
    });
    try {
      // Clicking the install action is the user's confirmation. Close active
      // sessions and hand the verified release to the installer immediately.
      final receipt = await bind.mainUpdateApply(digest: digest, disconnect: true);
      if (!mounted) return;
      final message = switch (receipt) {
        'waiting-idle' || 'queued' || 'applying' => '${translate('Installing update')}$target',
        'applied' => '${translate('Finished')}$target',
        _ => '${translate('Install latest version')}$target · ${translate('Waiting')}',
      };
      setState(() {
        _installNotice = message;
        if (const {'queued', 'waiting-idle', 'applying', 'applied'}.contains(receipt)) {
          _acceptedDigest = digest;
        }
      });
    } catch (error) {
      if (!mounted) return;
      setState(() {
        _installFailed = true;
        _acceptedDigest = null;
        final detail = error is FfiException ? error.message : error.toString();
        _installNotice = '${translate('Error')} · $detail';
      });
    }
  });

  Widget _restartButton(BuildContext context) {
    final state = _status['state'] as String? ?? 'idle';
    final digest = _installableDigest(_status);
    final activeStates = const {
      'checking',
      'downloading',
      'ready',
      'queued',
      'waiting-idle',
      'applying',
      'action-error',
      'deferred',
    };
    if (!activeStates.contains(state) && digest == null) {
      return const SizedBox.shrink();
    }
    final p = DeskPalette.of(context);
    final error = _installFailed && _installDigest == digest
        ? _installNotice
        : state == 'action-error'
            ? _status['action_error'] ?? _status['error']
            : null;
    final failed = error is String && error.isNotEmpty;
    final queued = !failed &&
        (_status['queued_digest'] == digest || _acceptedDigest == digest);
    final acceptedInstalling = !failed && _acceptedDigest == digest;
    final version = _status['downloaded_version'];
    final waiting = _status['waiting_for_session'] == true;
    final openSessions = waiting ? WorkspaceView.openSessionsAction(context) : null;
    final canRetry = waiting ||
        state == 'waiting-idle' && _status['waiting_for_session'] == false;
    final progress = _downloadProgress(_status);
    final downloading = state == 'downloading';
    final checking = state == 'checking';
    final installing = acceptedInstalling || state == 'applying';
    final label = switch ((failed, downloading, checking, installing, waiting, queued)) {
      (true, _, _, _, _, _) => translate('Retry installation'),
      (_, true, _, _, _, _) => progress == null
          ? translate('Downloading {}').replaceAll('{}', '')
          : '${(progress * 100).round()}%',
      (_, _, true, _, _, _) => translate('Waiting'),
      (_, _, _, true, _, _) => translate('Installing update'),
      (_, _, _, _, true, _) => translate('Update now'),
      (_, _, _, _, _, true) when canRetry => translate('Retry installation'),
      (_, _, _, _, _, true) => translate('Queued for installation'),
      _ => translate('Update now'),
    };
    final hint = [
      if (version is String && version.isNotEmpty) 'NearDesk $version',
      if (failed)
        error.toString()
      else if (waiting && !acceptedInstalling)
        translate('Disconnect all devices?')
      else if (downloading && progress != null)
        '${translate('Downloading')} ${(progress * 100).round()}%',
    ].join('\n');
    final canInstall = digest != null &&
        !downloading && !checking && !installing && (!queued || canRetry) &&
        !acceptedInstalling;
    return Padding(
      padding: const EdgeInsets.only(right: 6),
      child: Row(mainAxisSize: MainAxisSize.min, children: [
        if (openSessions != null)
          IconButton(
            tooltip: translate('Waiting for the current session to end'),
            icon: const Icon(Icons.devices, size: 16),
            constraints: const BoxConstraints.tightFor(width: 28, height: 26),
            padding: EdgeInsets.zero,
            onPressed: _requesting ? null : openSessions,
          ),
        Tooltip(
          message: hint,
          child: TextButton.icon(
            key: const ValueKey('workspace-restart-update'),
            onPressed: _requesting || !canInstall ? null : () => _install(digest!),
            style: TextButton.styleFrom(
              foregroundColor: failed ? p.danger : p.onAccent,
              backgroundColor: failed ? p.dangerSoft : p.accent,
              disabledForegroundColor: downloading || checking || installing
                  ? p.onAccent.withOpacity(.9)
                  : p.muted,
              disabledBackgroundColor: downloading || checking || installing
                  ? p.accent.withOpacity(.7)
                  : p.inset,
              padding: const EdgeInsets.symmetric(horizontal: 10),
              minimumSize: const Size(0, 26),
              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(7)),
              textStyle: const TextStyle(fontSize: 12, fontWeight: FontWeight.w600),
            ),
            icon: downloading || checking || installing
                ? SizedBox(
                    width: 14,
                    height: 14,
                    child: CircularProgressIndicator(
                      strokeWidth: 2,
                      value: downloading ? progress : null,
                      color: p.onAccent,
                    ),
                  )
                : Icon(queued && !canRetry ? Icons.schedule : Icons.restart_alt_rounded, size: 16),
            label: Text(_requesting ? translate('Waiting') : label),
          ),
        ),
      ]),
    );
  }

double? _downloadProgress(Map<String, dynamic> status) {
  final downloaded = status['downloaded_bytes'];
  final total = status['download_total'];
  if (downloaded is! num || total is! num || total <= 0) return null;
  return (downloaded / total).clamp(0.0, 1.0).toDouble();
}

  @override
  Widget build(BuildContext context) {
    if (widget._restartButton) return _restartButton(context);
    final reportedState = _status['state'] as String? ?? 'idle';
    if (reportedState == 'unsupported') return const SizedBox.shrink();
    // A feed check can finish for the running release while a newer download is ready.
    final previousResult = (reportedState == 'applied' ||
            (reportedState == 'rolled-back' && _status['target_version'] != _status['downloaded_version'])) &&
        _installableDigest(_status) != null;
    final state = previousResult ? 'ready' : reportedState;
    final target = _status[previousResult ? 'downloaded_version' : 'target_version'] as String?;
    final installed = _status['host_version'] as String?;
    final running = _status['component_version'] as String?;
    final runningDigest = _status['running_digest'];
    final queuedDigest = _status['queued_digest'];
    final error = _status['error'] as String?;
    final acceptedInstalling = _acceptedDigest != null &&
        _acceptedDigest == _status['downloaded_digest'] &&
        state != 'action-error' &&
        state != 'deferred' &&
        !(state == 'applied' && runningDigest == _acceptedDigest) &&
        !(state == 'rolled-back' && runningDigest != _acceptedDigest);
    final busy = _requesting ||
        acceptedInstalling ||
        state == 'applying' ||
        state == 'queued' ||
        state == 'rolling-back' ||
        state == 'waiting-idle';
    final checking = state == 'checking' || state == 'downloading';
    final waitingForSession = _status['waiting_for_session'];
    final label = acceptedInstalling
        ? translate('Installing update')
        : switch (state) {
            'checking' => translate('Waiting'),
            'waiting-idle' when waitingForSession == true =>
              translate('Waiting for the current session to end'),
            'waiting-idle' when waitingForSession == false =>
              translate('Preparing to install update'),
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
    final p = DeskPalette.of(context);
    final downloaded = _status['downloaded_version'] as String?;
    final canRollback = !busy &&
        _status['can_rollback'] == true &&
        runningDigest is String &&
        runningDigest.isNotEmpty;
    final statusDotColor = switch (state) {
      'applied' || 'rolled-back' => p.success,
      'action-error' || 'deferred' => p.amber,
      'checking' ||
      'downloading' ||
      'applying' ||
      'queued' ||
      'waiting-idle' ||
      'ready' =>
        p.accent,
      _ => p.muted,
    };
    final showDownloaded = downloaded != null &&
        downloaded.isNotEmpty &&
        (downloaded != installed ||
            state == 'ready' ||
            state == 'queued' ||
            state == 'waiting-idle' ||
            state == 'applying');
    final versions = <(String, String)>[
      if (installed != null) (translate('Installed version'), installed),
      if (showDownloaded) (translate('Downloaded version'), downloaded),
      if (running != null && running != installed)
        (translate('Active component version'), running),
      if (_status['can_rollback'] == true)
        (
          translate('Previous version'),
          (_status['previous_version'] as String?) ??
              translate('Built-in version')
        ),
    ];
    final buttonLabelStyle = Theme.of(context)
        .textTheme
        .labelLarge
        ?.copyWith(fontSize: 12.5, fontWeight: FontWeight.w500);
    final secondaryButtonStyle = TextButton.styleFrom(
      foregroundColor: p.text,
      disabledForegroundColor: p.muted.withOpacity(0.55),
      backgroundColor: p.surface,
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
      minimumSize: const Size(0, 32),
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
      side: BorderSide(color: p.outline),
      textStyle: buttonLabelStyle,
    );
    final disabledRollbackStyle = secondaryButtonStyle.copyWith(
      side: WidgetStatePropertyAll(BorderSide(color: p.border)),
    );
    final acknowledged = queuedDigest is String &&
        queuedDigest == _status['downloaded_digest'] &&
        waitingForSession is bool && state == 'waiting-idle';
    final showNotice = _installNotice != null &&
        (!acknowledged || _requesting || _installFailed) &&
        _installDigest == _status['downloaded_digest'] &&
        _installDigest != runningDigest &&
        state != 'applying' &&
        state != 'applied' &&
        state != 'rolling-back' &&
        state != 'rolled-back';
    final content =
        Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      SwitchListTile.adaptive(
        dense: true,
        contentPadding: EdgeInsets.zero,
        title: Text(translate('Automatically update NearDesk'),
            style: TextStyle(
                color: p.text, fontSize: 13.5, fontWeight: FontWeight.w600)),
        subtitle: Text(translate('Download updates and install when no sessions or transfers are active'),
            style: TextStyle(color: p.muted, fontSize: 12)),
        value: _status['enabled'] == true,
        onChanged: (value) async {
          await bind.mainUpdateSetEnabled(enabled: value);
          _refresh();
        },
      ),
      const SizedBox(height: 6),
      Container(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
        decoration: BoxDecoration(
          color: p.surfaceAlt,
          borderRadius: BorderRadius.circular(10),
          border: Border.all(color: p.border),
        ),
        child: Wrap(
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 12,
          runSpacing: 10,
          children: [
            Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(mainAxisSize: MainAxisSize.min, children: [
                  Container(
                    width: 7,
                    height: 7,
                    decoration: BoxDecoration(
                        color: statusDotColor, shape: BoxShape.circle),
                  ),
                  const SizedBox(width: 8),
                  Flexible(
                    child: Text(
                      '${translate('Status')}: $label'
                      '${target == null ? '' : ' ($target)'}',
                      style: TextStyle(
                          color: p.text,
                          fontSize: 13,
                          fontWeight: FontWeight.w500),
                    ),
                  ),
                ]),
                if (state == 'waiting-idle' && !acceptedInstalling)
                  Padding(
                    padding: const EdgeInsets.only(top: 4, left: 15),
                    child: Text(
                      switch (waitingForSession) {
                        true => translate('Installation will start when remote control, manual transfers and other sessions end'),
                        false => translate('Folder sync will resume automatically after the update'),
                        _ => '${translate('Will update when idle')} · ${translate('Remote Control')} / ${translate('File Transfer')}',
                      },
                      style: TextStyle(color: p.muted, fontSize: 12),
                    ),
                  ),
              ],
            ),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                InstallDownloadedUpdateButton(
                  status: _status,
                  label: translate(acceptedInstalling
                      ? 'Installing update'
                      : acknowledged && waitingForSession != true
                      ? 'Retry installation' : 'Install latest version'),
                  submitting: _requesting || acceptedInstalling,
                  onInstall: _install,
                ),
                OutlinedButton.icon(
                  style: OutlinedButton.styleFrom(
                    padding:
                        const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
                    minimumSize: const Size(0, 32),
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    textStyle: buttonLabelStyle,
                  ),
                  onPressed: busy || checking
                      ? null
                      : () => _request(() => bind.mainUpdateCheckNow()),
                  icon: const Icon(Icons.refresh_rounded, size: 15),
                  label: Text(translate('Check for updates')),
                ),
                if (queuedDigest is String &&
                    (state == 'queued' || state == 'waiting-idle'))
                  TextButton(
                    style: secondaryButtonStyle,
                    onPressed: _requesting
                        ? null
                        : () => _request(() async {
                              try {
                                await bind.mainUpdateCancel(
                                    digest: queuedDigest);
                                if (mounted) {
                                  setState(() {
                                    _installNotice = null;
                                    _installFailed = false;
                                  });
                                }
                              } catch (error) {
                                if (mounted) {
                                  setState(() {
                                    _installFailed = true;
                                    _installNotice = error.toString();
                                    _installDigest = queuedDigest;
                                  });
                                }
                              }
                            }),
                    child: Text(translate('Cancel')),
                  ),
                TextButton(
                  style:
                      canRollback ? secondaryButtonStyle : disabledRollbackStyle,
                  onPressed: canRollback
                      ? () => _request(() => bind.mainUpdateRollback(
                            digest: runningDigest,
                          ))
                      : null,
                  child: Text(translate('Roll back to previous version')),
                ),
              ],
            ),
          ],
        ),
      ),
      if (showNotice)
        Padding(
          padding: const EdgeInsets.only(top: 10),
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
              color: _installFailed ? p.dangerSoft : p.inset,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                  color: _installFailed
                      ? p.danger.withOpacity(0.3)
                      : p.border),
            ),
            child: Semantics(
              liveRegion: true,
              child: Text(
                _installNotice!,
                style: TextStyle(
                    color: _installFailed
                        ? Theme.of(context).colorScheme.error
                        : p.text,
                    fontSize: 12.5),
              ),
            ),
          ),
        ),
      if (error != null && error.isNotEmpty)
        Padding(
          padding: const EdgeInsets.only(top: 10),
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
              color: p.dangerSoft,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: p.danger.withOpacity(0.3)),
            ),
            child: Text(error,
                style: TextStyle(
                    color: Theme.of(context).colorScheme.error,
                    fontSize: 12.5)),
          ),
        ),
      if (_status['action_error'] != null && _status['action_error'] != error)
        Padding(
          padding: const EdgeInsets.only(top: 8),
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
              color: p.dangerSoft,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: p.danger.withOpacity(0.3)),
            ),
            child: Text(_status['action_error'] as String,
                style: TextStyle(
                    color: Theme.of(context).colorScheme.error,
                    fontSize: 12.5)),
          ),
        ),
      if (versions.isNotEmpty)
        Padding(
          padding: const EdgeInsets.only(top: 10),
          child: Wrap(
            spacing: 18,
            runSpacing: 6,
            children: [
              for (final (key, value) in versions)
                Row(mainAxisSize: MainAxisSize.min, children: [
                  Text(key, style: TextStyle(color: p.muted, fontSize: 12)),
                  const SizedBox(width: 6),
                  SelectableText(value,
                      style: DeskTokens.mono.copyWith(
                          color: p.text,
                          fontSize: 12,
                          fontWeight: FontWeight.w500)),
                ]),
            ],
          ),
        ),
    ]);
    return widget.wrapper != null ? widget.wrapper!(content) : content;
  }
}

String? _installableDigest(Map<String, dynamic> status) {
  final digest = status['downloaded_digest'];
  if (status['can_update'] != true || digest is! String || digest.isEmpty ||
      digest == status['running_digest'] ||
      status['state'] == 'applying' || status['state'] == 'rolling-back') {
    return null;
  }
  return digest;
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
    final digest = _installableDigest(status);
    if (digest == null) return const SizedBox.shrink();
    return ElevatedButton(
      style: ElevatedButton.styleFrom(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
        minimumSize: const Size(0, 32),
        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        textStyle: Theme.of(context)
            .textTheme
            .labelLarge
            ?.copyWith(fontSize: 12.5, fontWeight: FontWeight.w600),
      ),
      onPressed: submitting ? null : () => onInstall(digest),
      child: Text(label),
    );
  }
}
