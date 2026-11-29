import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/workspace_ssh_window.dart';
import 'package:flutter_hbb/models/contact_workspace_bridge.dart';

void main() {
  testWidgets('paired Windows computer opens WSL without asking for SSH details',
      (tester) async {
    final calls = <Map<String, dynamic>>[];
    ContactWorkspaceBridge.handler = (request) async {
      calls.add(request);
      if (request['action'] == 'ssh-hosts') return {
        'selected': 'pc',
        'hosts': [
          {'id': 'other', 'name': 'Other PC', 'platform': 'Windows'},
          {'id': 'pc', 'name': 'Office PC', 'platform': 'Windows'}
        ]
      };
      return <String, dynamic>{};
    };
    addTearDown(() => ContactWorkspaceBridge.handler = null);
    await tester.pumpWidget(MaterialApp(home: WorkspaceSshWindow(
      readPeerOption: (_, __) => '',
    )));
    await tester.pumpAndSettle();
    expect(find.text('Office PC · pc'), findsOneWidget);
    expect(find.text('远端 SSH 服务端口'), findsNothing);
    await tester.tap(find.text('进入 WSL'));
    await tester.pumpAndSettle();
    expect(calls.last, {'action': 'open-wsl', 'peer': 'pc'});
    await tester.scrollUntilVisible(find.text('本机端口转发').hitTestable(), 100,
        scrollable: find.byType(Scrollable).first);
    await tester.tap(find.text('本机端口转发'));
    await tester.pumpAndSettle();
    await tester.scrollUntilVisible(find.text('连接选项').hitTestable(), 100,
        scrollable: find.byType(Scrollable).first);
    await tester.tap(find.text('连接选项'));
    await tester.pumpAndSettle();
    expect(find.text('远端 SSH 服务端口'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('unverified computer offers verification before either connection',
      (tester) async {
    var paired = false;
    ContactWorkspaceBridge.handler = (request) async {
      if (request['action'] == 'ssh-verify') paired = true;
      if (request['action'] == 'ssh-hosts') return {
        'hosts': [
          {'id': 'pc', 'name': 'Office PC', 'platform': 'Windows',
           'requires_verification': !paired}
        ]
      };
      return <String, dynamic>{};
    };
    addTearDown(() => ContactWorkspaceBridge.handler = null);
    await tester.pumpWidget(MaterialApp(home: WorkspaceSshWindow(
      readPeerOption: (_, __) => '',
    )));
    await tester.pumpAndSettle();
    FilledButton button(String title) => tester.widget<FilledButton>(
        find.ancestor(of: find.text(title), matching: find.byWidgetPredicate((w) => w is FilledButton)));
    expect(button('进入 WSL').onPressed, isNull);
    expect(button('打开 WezTerm').onPressed, isNull);
    await tester.tap(find.text('验证这台电脑'));
    await tester.pumpAndSettle();
    expect(button('进入 WSL').onPressed, isNotNull);
    expect(button('打开 WezTerm').onPressed, isNotNull);
  });
}
