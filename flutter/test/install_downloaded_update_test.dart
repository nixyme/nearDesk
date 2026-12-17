import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/desktop/pages/workspace_view.dart';
import 'package:flutter_hbb/desktop/widgets/automatic_updates.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/native_model.dart';
import 'package:flutter_test/flutter_test.dart';

class _UpdateBinding implements RustdeskImpl {
  _UpdateBinding({
    this.status = const {
      'state': 'deferred',
      'can_rollback': true,
      'running_digest': null,
      'error': 'Download timed out',
    },
  });

  final Map<String, dynamic> status;
  int reads = 0;
  Completer<String>? startup;
  final requests = <String>[];
  final cancellations = <String>[];
  final receipt = Completer<String>();

  @override
  dynamic noSuchMethod(Invocation call) {
    if (call.memberName == #translate) return call.namedArguments[#name];
    if (call.memberName == #mainUpdateStatus) {
      reads++;
      return startup?.future ?? Future.value(jsonEncode(status));
    }
    if (call.memberName == #mainUpdateApply) {
      requests.add(call.namedArguments[#digest] as String);
      return receipt.future;
    }
    if (call.memberName == #mainUpdateCancel) {
      cancellations.add(call.namedArguments[#digest] as String);
      return Future<void>.value();
    }
    return super.noSuchMethod(call);
  }
}

void main() {
  const queued = {
    'state': 'waiting-idle',
    'host_version': '1.5.163',
    'downloaded_version': '1.5.166',
    'downloaded_digest': 'selected',
    'running_digest': 'installed',
    'can_update': true,
  };

  const restart = {...queued, 'restart_required': true};
  final prompt = find.byKey(const ValueKey('workspace-restart-update'));
  Future<void> notify(WidgetTester tester, Map<String, dynamic> status) async {
    expect(await PlatformFFI.instance.tryHandle({
      'name': 'auto_update',
      'status': jsonEncode(status),
    }), isTrue);
    await tester.pump();
  }

  testWidgets('only a verified restart appears at bottom left, without polling',
      (tester) async {
    final binding = _UpdateBinding(status: {...queued, 'restart_required': false});
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(MaterialApp(home: WorkspaceView(
      hosts: const [],
      localId: '123456',
      localReady: true,
      onRefresh: () {},
      onSettings: () {},
      onLocalAccess: () {},
      onOpenReceived: () {},
      onConnect: (_) {},
      onConversation: (_) {},
      onFavorite: (_) {},
      conversationBuilder: (_) => const SizedBox(),
      syncPage: const SizedBox(),
      sessionsPage: const SizedBox(),
      statusFooter: const Row(mainAxisSize: MainAxisSize.min, children: [
        AutomaticUpdates.restartButton(),
        Text('Online'),
      ]),
    )));
    await tester.pump();
    expect(prompt, findsNothing);
    await tester.pump(const Duration(minutes: 5));
    expect(binding.reads, 1);
    for (final status in [
      {...restart, 'state': 'downloading'},
      {...restart, 'can_update': false},
      {...restart, 'downloaded_digest': ''},
      {...restart, 'running_digest': 'selected'},
      {...restart, 'state': 'rolling-back'},
      {...restart, 'state': 'applying'},
    ]) {
      await notify(tester, status);
      expect(prompt, findsNothing);
    }
    await notify(tester, restart);
    expect(tester.getTopLeft(prompt).dx, lessThan(24));
    expect(tester.getCenter(prompt).dy, greaterThan(560));
    expect(tester.getRect(prompt).right, lessThan(tester.getRect(find.text('Online')).left));
    expect(binding.requests, isEmpty);
    await notify(tester, {...restart, 'restart_required': false});
    expect(prompt, findsNothing);
    await tester.pumpWidget(const SizedBox());
    expect(await PlatformFFI.instance.tryHandle({'name': 'auto_update'}), isFalse);
  });

  testWidgets('a delayed snapshot cannot replace a new offer and one click queues it once',
      (tester) async {
    final binding = _UpdateBinding(status: restart)..startup = Completer<String>();
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(
        body: AutomaticUpdates.restartButton())));
    await notify(tester, restart);
    binding.startup!.complete(jsonEncode({...restart, 'downloaded_digest': 'old'}));
    binding.startup = null;
    await tester.pump();
    await tester.tap(prompt);
    await tester.pump();
    await tester.tap(prompt);
    expect(binding.requests, ['selected']);
    binding.receipt.complete('waiting-idle');
    await tester.pump();
    expect(find.text('Queued for installation'), findsOneWidget);
    await notify(tester, {...restart, 'queued_digest': 'selected'});
    await tester.tap(prompt);
    expect(binding.requests, ['selected']);
    await notify(tester, {...restart, 'state': 'applied', 'running_digest': 'selected'});
    expect(prompt, findsNothing);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('a failed click can retry and the error belongs to that download only',
      (tester) async {
    final binding = _UpdateBinding(status: restart);
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(
        body: AutomaticUpdates.restartButton())));
    await tester.pump();
    await tester.tap(prompt);
    binding.receipt.completeError(StateError('task unavailable'));
    await tester.pump();
    expect(find.text('Retry installation'), findsOneWidget);
    expect(tester.widget<TextButton>(prompt).onPressed, isNotNull);
    await notify(tester, {...restart, 'downloaded_digest': 'next'});
    expect(find.text('Update now'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('cancel targets the queued release when a newer download exists', (tester) async {
    final binding = _UpdateBinding(status: {...queued, 'queued_digest':'earlier-release'});
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: AutomaticUpdates())));
    await tester.pump();
    await tester.tap(find.widgetWithText(TextButton, 'Cancel'));
    await tester.pump();
    expect(binding.cancellations, ['earlier-release']);
    expect(binding.requests, isEmpty);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('a queued host distinguishes user sessions from resumable folder sync', (tester) async {
    final binding = _UpdateBinding(status: {
      ...queued,
      'target_version': '1.5.166',
      'queued_digest': 'selected',
      'waiting_for_session': true,
    });
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: AutomaticUpdates())));
    await tester.pump();
    expect(find.textContaining('Waiting for the current session to end'), findsOneWidget);
    final button = find.widgetWithText(ElevatedButton, 'Retry installation');
    await tester.tap(button);
    await tester.pump();
    expect(binding.requests, ['selected']);
    expect(tester.widget<ElevatedButton>(button).onPressed, isNull);
    binding.receipt.complete('waiting-idle');
    binding.status['waiting_for_session'] = false;
    await tester.pump(const Duration(seconds: 2));
    await tester.pump();
    expect(find.textContaining('Preparing to install update (1.5.166)'), findsOneWidget);
    expect(find.textContaining('Folder sync will resume automatically'), findsOneWidget);
    expect(find.textContaining('Waiting for the current session to end'), findsNothing);
    expect(find.textContaining('Queued for installation'), findsNothing);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('the settings card waits for and displays the selected install receipt', (tester) async {
    final binding = _UpdateBinding(status: Map.of(queued));
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: AutomaticUpdates())));
    await tester.pump();
    final button = find.widgetWithText(ElevatedButton, 'Install latest version');
    await tester.tap(button);
    await tester.pump();
    expect(binding.requests, ['selected']);
    expect(tester.widget<ElevatedButton>(button).onPressed, isNull);
    await tester.tap(button);
    expect(binding.requests, ['selected']);
    expect(find.text('Queued for installation (1.5.166) · Will update when idle'), findsNothing);
    binding.receipt.complete('waiting-idle');
    await tester.pump();
    expect(find.text('Queued for installation (1.5.166) · Will update when idle'), findsOneWidget);
    expect(tester.widget<ElevatedButton>(button).onPressed, isNotNull);
    binding.status['state'] = 'applying';
    await tester.pump(const Duration(seconds: 2));
    await tester.pump();
    expect(find.text('Queued for installation (1.5.166) · Will update when idle'), findsNothing);
    expect(button, findsNothing);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('an old service acknowledgement waits for the next status', (tester) async {
    final binding = _UpdateBinding(status: {...queued, 'state': 'ready'});
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: AutomaticUpdates())));
    await tester.pump();
    await tester.tap(find.widgetWithText(ElevatedButton, 'Install latest version'));
    binding.receipt.complete('{}');
    await tester.pump();
    expect(find.text('Install latest version (1.5.166) · Waiting'), findsOneWidget);
    expect(find.textContaining('Finished'), findsNothing);
    binding.status['state'] = 'waiting-idle';
    await tester.pump(const Duration(seconds: 2));
    await tester.pump();
    expect(find.text('Install latest version (1.5.166) · Waiting'), findsNothing);
    expect(find.text('Status: Will update when idle'), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('a service refusal stays visible when the on-disk request is queued', (tester) async {
    final binding = _UpdateBinding(status: queued);
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: AutomaticUpdates())));
    await tester.pump();
    await tester.tap(find.widgetWithText(ElevatedButton, 'Install latest version'));
    binding.receipt.completeError(StateError('recovery task unavailable'));
    await tester.pump();
    await tester.pump(const Duration(seconds: 2));
    expect(find.textContaining('recovery task unavailable'), findsOneWidget);
    expect(binding.requests, ['selected']);
    await tester.pumpWidget(const SizedBox());
  });

  for (final previousState in ['applied', 'rolled-back']) {
    testWidgets('a previous $previousState result cannot hide the next install attempt', (tester) async {
      final binding = _UpdateBinding(status: {
        ...queued,
        'state': previousState,
        'target_version': '1.5.163',
      });
      PlatformFFI.instance.setBindingForTesting(binding);
      await tester.pumpWidget(const MaterialApp(home: Scaffold(body: AutomaticUpdates())));
      await tester.pump();
      final button = find.widgetWithText(ElevatedButton, 'Install latest version');
      await tester.tap(button);
      await tester.pump();
      binding.receipt.completeError(StateError('recovery task unavailable'));
      await tester.pump();
      expect(binding.requests, ['selected']);
      expect(find.textContaining('recovery task unavailable'), findsOneWidget);
      expect(find.text('Status: Update downloaded (1.5.166)'), findsOneWidget);
      binding.status.addAll({
        'state': 'applied',
        'running_digest': 'selected',
        'target_version': '1.5.166',
        'can_update': false,
      });
      await tester.pump(const Duration(seconds: 2));
      await tester.pump();
      expect(find.textContaining('recovery task unavailable'), findsNothing);
      expect(find.text('Status: Finished (1.5.166)'), findsOneWidget);
      expect(button, findsNothing);
      binding.status['state'] = 'checking';
      await tester.pump(const Duration(seconds: 2));
      await tester.pump();
      expect(find.textContaining('recovery task unavailable'), findsNothing);
      await tester.pumpWidget(const SizedBox());
    });
  }

  testWidgets('missing running digest disables rollback and download errors are visible', (tester) async {
    PlatformFFI.instance.setBindingForTesting(_UpdateBinding());
    await tester.pumpWidget(const MaterialApp(home: Scaffold(body: AutomaticUpdates())));
    await tester.pump();
    expect(find.text('Download timed out'), findsOneWidget);
    final rollback = tester.widget<TextButton>(find.widgetWithText(TextButton, 'Roll back to previous version'));
    expect(rollback.onPressed, isNull);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('a downloaded or queued release can be installed with one tap',
      (tester) async {
    final requests = <String>[];
    Future<void> show(String state, {bool canUpdate = true}) async {
      await tester.pumpWidget(MaterialApp(
        home: Scaffold(body: InstallDownloadedUpdateButton(
          status: {
            'state': state,
            'can_update': canUpdate,
            'downloaded_digest': 'verified-release',
          },
          label: '安装新版',
          submitting: false,
          onInstall: requests.add,
        )),
      ));
    }

    for (final state in ['ready', 'queued', 'waiting-idle', 'action-error']) {
      await show(state);
      await tester.tap(find.text('安装新版'));
    }
    expect(requests, List.filled(4, 'verified-release'));
    await show('applying');
    expect(find.text('安装新版'), findsNothing);
    await show('applied', canUpdate: false);
    expect(find.text('安装新版'), findsNothing);
  });
}
