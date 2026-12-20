import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/desktop/pages/workspace_view.dart';
import 'package:flutter_hbb/desktop/widgets/automatic_updates.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/native_model.dart';
import 'package:flutter_test/flutter_test.dart';

class _UpdateBinding implements RustdeskImpl {
  _UpdateBinding({required this.status});

  final Map<String, dynamic> status;
  final requests = <String>[];
  final disconnect = <bool>[];
  final apply = Completer<String>();

  @override
  dynamic noSuchMethod(Invocation call) {
    if (call.memberName == #translate) return call.namedArguments[#name];
    if (call.memberName == #mainUpdateStatus) {
      return Future.value(jsonEncode(status));
    }
    if (call.memberName == #mainUpdateApply) {
      requests.add(call.namedArguments[#digest] as String);
      disconnect.add(call.namedArguments[#disconnect] as bool);
      return apply.future;
    }
    if (call.memberName == #mainUpdateCancel ||
        call.memberName == #mainUpdateCheckNow ||
        call.memberName == #mainUpdateSetEnabled) {
      return Future<void>.value();
    }
    return super.noSuchMethod(call);
  }
}

const _ready = <String, dynamic>{
  'state': 'ready',
  'host_version': '1.5.215',
  'downloaded_version': '1.5.216',
  'downloaded_digest': 'selected',
  'running_digest': 'installed',
  'can_update': true,
};

Future<void> _pumpSettings(WidgetTester tester, _UpdateBinding binding) async {
  PlatformFFI.instance.setBindingForTesting(binding);
  await tester.pumpWidget(const MaterialApp(
    home: Scaffold(body: AutomaticUpdates()),
  ));
  await tester.pump();
}

void main() {
  testWidgets('one click starts installation directly from the settings card',
      (tester) async {
    final binding = _UpdateBinding(status: Map.of(_ready));
    await _pumpSettings(tester, binding);

    final button =
        find.widgetWithText(ElevatedButton, 'Install latest version');
    expect(button, findsOneWidget);
    await tester.tap(button);
    await tester.pump();

    expect(binding.requests, ['selected']);
    expect(binding.disconnect, [true]);
    expect(find.byType(AlertDialog), findsNothing);
    expect(tester.widget<ElevatedButton>(find.byType(ElevatedButton)).onPressed,
        isNull);
    expect(find.text('Queued for installation'), findsNothing);

    binding.apply.complete('queued');
    await tester.pump();
    expect(find.byType(AlertDialog), findsNothing);
    expect(find.text('Installing update'), findsWidgets);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('the main-window update button also confirms with one click',
      (tester) async {
    final binding = _UpdateBinding(status: {
      ..._ready,
      'restart_required': true,
      'waiting_for_session': true,
    });
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(
      home: Scaffold(body: AutomaticUpdates.restartButton()),
    ));
    await tester.pump();

    final button = find.byKey(const ValueKey('workspace-restart-update'));
    expect(button, findsOneWidget);
    await tester.tap(button);
    await tester.pump();

    expect(binding.requests, ['selected']);
    expect(binding.disconnect, [true]);
    expect(find.byType(AlertDialog), findsNothing);
    expect(tester.widget<TextButton>(button).onPressed, isNull);

    binding.apply.complete('applying');
    await tester.pump();
    expect(find.byType(AlertDialog), findsNothing);
    expect(find.text('Disconnect all devices?'), findsNothing);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('a second click cannot submit the same installation twice',
      (tester) async {
    final binding = _UpdateBinding(status: Map.of(_ready));
    await _pumpSettings(tester, binding);
    final button = find.byType(ElevatedButton);

    await tester.tap(button);
    await tester.pump();
    await tester.tap(button);
    await tester.pump();

    expect(binding.requests, ['selected']);
    expect(binding.disconnect, [true]);
    expect(find.byType(AlertDialog), findsNothing);
    binding.apply.complete('queued');
    await tester.pump();
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
      'the compact restart action remains hidden without a verified update',
      (tester) async {
    final binding = _UpdateBinding(status: {
      'state': 'idle',
      'can_update': false,
      'downloaded_digest': '',
      'restart_required': false,
    });
    PlatformFFI.instance.setBindingForTesting(binding);
    await tester.pumpWidget(const MaterialApp(
      home: Scaffold(body: AutomaticUpdates.restartButton()),
    ));
    await tester.pump();
    expect(
        find.byKey(const ValueKey('workspace-restart-update')), findsNothing);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('the reusable install button forwards its verified digest once',
      (tester) async {
    final digests = <String>[];
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: InstallDownloadedUpdateButton(
          status: Map.of(_ready),
          label: 'Install latest version',
          submitting: false,
          onInstall: digests.add,
        ),
      ),
    ));
    await tester.tap(find.text('Install latest version'));
    expect(digests, ['selected']);
  });
}
