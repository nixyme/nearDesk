import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/contact_tools_panel.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/models/contact_model.dart';

void main() {
  const host = WorkspaceHost(id: 'pc', name: 'pc9950', platform: 'Windows');
  testWidgets('hardware tools route to this conversation host', (tester) async {
    final actions = <WorkspaceAction>[];
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: ContactHardwarePanel(host: host, onOpen: actions.add))));
    expect(find.text('pc9950 的硬件'), findsOneWidget);
    await tester.tap(find.text('硬件终端'));
    await tester.tap(find.text('日志与固件文件'));
    expect(actions, [WorkspaceAction.terminal, WorkspaceAction.files]);
  });

  testWidgets(
      'connection settings retry failures and reflect saved preferences',
      (tester) async {
    tester.view.physicalSize = const Size(900, 850);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    var failLoad = true, failSave = true, forgotten = false;
    var preferences = const ContactConnectionPreferences(
        rememberPassword: true, hasPassword: true);
    final changes = <bool>[];
    final extras = <ContactConnectionAction>[];
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: ContactConnectionPanel(
                host: host,
                onExtra: extras.add,
                load: () async {
                  if (failLoad) throw StateError('unavailable');
                  return preferences;
                },
                remember: (value) async {
                  if (failSave) throw StateError('save failed');
                  changes.add(value);
                  return preferences = ContactConnectionPreferences(
                      rememberPassword: value, hasPassword: false);
                },
                forget: () async {
                  forgotten = true;
                  return preferences = const ContactConnectionPreferences(
                      rememberPassword: false, hasPassword: false);
                }))));
    await tester.pumpAndSettle();
    expect(find.textContaining('unavailable'), findsOneWidget);
    expect(find.byKey(const ValueKey('remember-password')), findsNothing);
    failLoad = false;
    await tester.tap(find.byTooltip('刷新连接设置'));
    await tester.pumpAndSettle();
    SwitchListTile toggle() => tester.widget<SwitchListTile>(
        find.byKey(const ValueKey('remember-password')));
    expect(toggle().value, isTrue);
    toggle().onChanged!(false);
    await tester.pumpAndSettle();
    expect(toggle().value, isTrue);
    expect(find.textContaining('save failed'), findsOneWidget);
    failSave = false;
    toggle().onChanged!(false);
    await tester.pumpAndSettle();
    expect(changes, [false]);
    expect(toggle().value, isFalse);
    expect(
        tester
            .widget<OutlinedButton>(
                find.byKey(const ValueKey('forget-password')))
            .onPressed,
        isNull);
    preferences = const ContactConnectionPreferences(
        rememberPassword: true, hasPassword: true);
    await tester.tap(find.byTooltip('刷新连接设置'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('forget-password')));
    await tester.pumpAndSettle();
    expect(forgotten, isTrue);
    expect(toggle().value, isFalse);
    await tester.tap(find.byKey(const ValueKey('connect-tunnel')));
    expect(extras, [ContactConnectionAction.tunnel]);
    expect(tester.takeException(), isNull);
  });
}
