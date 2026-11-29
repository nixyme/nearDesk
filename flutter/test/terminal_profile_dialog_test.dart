import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/terminal_profile_dialog.dart';
import 'package:flutter_hbb/models/terminal_launch_profile.dart';

void main() {
  Future<void> open(
      WidgetTester tester, ValueChanged<TerminalLaunchProfile?> result) async {
    tester.view.physicalSize = const Size(1000, 900);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: Builder(
      builder: (context) => TextButton(
        onPressed: () async => result(await showTerminalProfileDialog(context)),
        child: const Text('Open'),
      ),
    ))));
    await tester.tap(find.text('Open'));
    await tester.pumpAndSettle();
  }

  testWidgets('WSL can use the remote default distribution', (tester) async {
    TerminalLaunchProfile? result;
    await open(tester, (value) => result = value);
    await tester.tap(find.byKey(const ValueKey('terminal-profile-open')));
    await tester.pumpAndSettle();
    expect(result!.toJson(), {'kind': 'wsl', 'distribution': '', 'user': ''});
  });

  testWidgets('WSL rejects option-like names and supports a named distribution',
      (tester) async {
    TerminalLaunchProfile? result;
    await open(tester, (value) => result = value);
    final distro = find.byKey(const ValueKey('terminal-wsl-distribution'));
    await tester.enterText(distro, '-e');
    await tester.tap(find.byKey(const ValueKey('terminal-profile-open')));
    await tester.pumpAndSettle();
    expect(find.text('名称无效'), findsOneWidget);
    expect(result, isNull);
    await tester.enterText(distro, 'Ubuntu-24.04');
    await tester.enterText(
        find.byKey(const ValueKey('terminal-wsl-user')), 'tao');
    await tester.tap(find.byKey(const ValueKey('terminal-profile-open')));
    await tester.pumpAndSettle();
    expect(result!.toJson(),
        {'kind': 'wsl', 'distribution': 'Ubuntu-24.04', 'user': 'tao'});
  });

  testWidgets('Windows SSH validates username and port before opening',
      (tester) async {
    TerminalLaunchProfile? result;
    await open(tester, (value) => result = value);
    await tester.tap(find.byKey(const ValueKey('terminal-environment')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Windows SSH').last);
    await tester.pumpAndSettle();
    expect(
        find.byKey(const ValueKey('terminal-wsl-distribution')), findsNothing);
    await tester.enterText(
        find.byKey(const ValueKey('terminal-ssh-port')), '65536');
    await tester.tap(find.byKey(const ValueKey('terminal-profile-open')));
    await tester.pumpAndSettle();
    expect(find.text('请输入 Windows 用户名'), findsOneWidget);
    expect(find.text('请输入 1–65535 的端口'), findsOneWidget);
    expect(result, isNull);
    await tester.enterText(
        find.byKey(const ValueKey('terminal-ssh-user')), 'Admin');
    await tester.enterText(
        find.byKey(const ValueKey('terminal-ssh-port')), '2222');
    await tester.tap(find.byKey(const ValueKey('terminal-profile-open')));
    await tester.pumpAndSettle();
    expect(result!.toJson(),
        {'kind': 'windows-ssh', 'user': 'Admin', 'port': 2222});
  });
}
