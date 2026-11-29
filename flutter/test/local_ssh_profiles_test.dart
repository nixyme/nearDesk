import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/local_ssh_profiles.dart';

void main() {
  testWidgets('provider saves separate logins, changes WSL mode and withdraws endpoints', (tester) async {
    tester.view.physicalSize = const Size(900, 1000);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    var saved = '';
    Future<void> open() async {
      await tester.pumpWidget(MaterialApp(home: Scaffold(body: LocalSshProfiles(
          key: UniqueKey(), read: () async => saved, write: (s) async { saved = s; }))));
      await tester.pumpAndSettle();
    }
    Finder input(String name) => find.widgetWithText(TextFormField, name);
    Future<void> tap(String name) async {
      await tester.tap(find.text(name).last);
      await tester.pumpAndSettle();
    }
    await open();
    await tap('提供 Windows SSH 终端');
    await tester.enterText(input('Windows 用户名'), 'devwin');
    await tester.enterText(input('Windows 端口'), '2207');
    await tap('提供 WSL 终端');
    await tester.enterText(input('发行版名称'), 'Ubuntu');
    await tester.enterText(input('WSL 用户名'), 'linux-user');
    await tester.enterText(input('WSL 端口'), '0');
    await tap('保存终端设置');
    expect(saved, isEmpty);
    await tester.enterText(input('WSL 端口'), '2228');
    await tap('保存终端设置');
    expect(jsonDecode(saved), {'windows': {'user': 'devwin', 'port': 2207},
      'wsl': {'mode': 'direct', 'distribution': 'Ubuntu', 'user': 'linux-user', 'port': 2228}});
    await open();
    expect(find.text('linux-user'), findsOneWidget);
    await tap('连接 WSL 的 SSH 服务');
    await tap('通过 Windows SSH 进入 WSL');
    await tap('保存终端设置');
    expect(jsonDecode(saved)['wsl'], {'mode': 'windows', 'distribution': 'Ubuntu'});
    await tap('提供 WSL 终端');
    await tap('提供 Windows SSH 终端');
    await tap('保存终端设置');
    expect(jsonDecode(saved), {'windows': null, 'wsl': null});
  });
}
