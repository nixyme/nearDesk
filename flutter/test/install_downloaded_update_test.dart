import 'package:flutter/material.dart';
import 'package:flutter_hbb/desktop/widgets/automatic_updates.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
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
