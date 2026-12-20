import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/desktop/widgets/copyable_contact_name.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/models/contact_groups.dart';
import 'package:flutter_hbb/desktop/pages/contact_list_actions.dart';
import 'package:flutter_hbb/desktop/pages/workspace_view.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/models/contact_model.dart';

void main() {
  testWidgets(
      'groups collapse, search reveals matches, and right click routes the selected peer',
      (tester) async {
    tester.view.physicalSize = const Size(1100, 850);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final actions = <String>[];
    var groups = const ContactGroups(
        grouped: true, names: ['户外'], members: {'field': '户外'});
    Widget app() => MaterialApp(
            home: WorkspaceView(
                hosts: const [
              WorkspaceHost(id: 'field', name: '外场电脑'),
              WorkspaceHost(id: 'lab', name: '实验室')
            ],
                localId: 'local',
                localReady: true,
                onRefresh: () {},
                onConnect: (_) {},
                onConversation: (_) {},
                onFavorite: (_) {},
                onSettings: () {},
                onLocalAccess: () {},
                onOpenReceived: () {},
                conversationBuilder: (host) => Text(host.name),
                syncPage: const SizedBox(),
                sessionsPage: const SizedBox(),
                groups: groups,
                onGrouped: (v) => groups = groups.display(v),
                onContactAction: (h, a) => actions.add('${h.id}:${a.name}'),
                onAssignGroup: (h, g) async {
                  groups = groups.assign(h.id, g);
                }));
    await tester.pumpWidget(app());
    await tester.tap(find.byKey(const ValueKey('contact-group-户外')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('host-field')), findsNothing);
    await tester.enterText(find.byKey(const ValueKey('host-search')), '外场');
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('host-field')), findsOneWidget);
    final point = tester.getCenter(find.byKey(const ValueKey('host-field')));
    final mouse = await tester.createGesture(
        kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton);
    await mouse.addPointer(location: point);
    await mouse.down(point);
    await mouse.up();
    await tester.pumpAndSettle();
    await tester.tap(find.text('对本机的访问权限…'));
    await tester.pumpAndSettle();
    expect(actions, ['field:${ContactListAction.permissions.name}']);
    await mouse.removePointer();
    await tester.tap(find.byKey(const ValueKey('contact-list-options')));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(CheckedPopupMenuItem<String>, '平铺列表'));
    await tester.pumpAndSettle();
    await tester.pumpWidget(app());
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('contact-group-户外')), findsNothing);
    expect(groups.grouped, isFalse);
    expect(groups.group('field'), '户外');
    expect(tester.takeException(), isNull);
  });
  testWidgets('copy buttons copy the full displayed contact name without opening it', (tester) async {
    String? copied;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(SystemChannels.platform,
        (call) async {
      if (call.method == 'Clipboard.setData') copied = (call.arguments as Map)['text'] as String;
      return null;
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(SystemChannels.platform, null));
    const name = '户外开发主机 / desktop-9950x';
    var opened = 0;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SizedBox(width: 170,
        child: GestureDetector(onTap: () => opened++, child: const CopyableContactName(name: name))))));
    await tester.tap(find.byTooltip('复制名称'));
    await tester.pump();
    expect(copied, name);
    expect(opened, 0);
    expect(tester.takeException(), isNull);
  });

  testWidgets('unverified nearby contacts can copy names without entering authentication', (tester) async {
    ContactListAction? selected;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: Builder(builder: (context) =>
      TextButton(onPressed: () => showContactMenu(context, const Offset(30, 30),
          const WorkspaceHost(id: '1944831557', name: 'tablet', requiresVerification: true),
          const ContactGroups(), (action) => selected = action, (_) async {}),
          child: const Text('Menu'))))));
    await tester.tap(find.text('Menu'));
    await tester.pumpAndSettle();
    expect(find.text('发送文件…'), findsNothing);
    expect(find.text('打开会话'), findsOneWidget);
    expect(find.text('验证并添加联系人'), findsOneWidget);
    await tester.tap(find.text('复制名称'));
    await tester.pumpAndSettle();
    expect(selected, ContactListAction.copyName);
  });

  testWidgets('unverified contacts keep the local delete action', (tester) async {
    ContactListAction? selected;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: Builder(builder: (context) =>
      TextButton(onPressed: () => showContactMenu(context, const Offset(30, 30),
          const WorkspaceHost(id: '1944831557', name: 'desktop-9950x', requiresVerification: true),
          const ContactGroups(), (action) => selected = action, (_) async {}),
          child: const Text('Menu'))))));
    await tester.tap(find.text('Menu'));
    await tester.pumpAndSettle();
    expect(find.text('删除联系人'), findsOneWidget);
    await tester.tap(find.text('删除联系人'));
    await tester.pumpAndSettle();
    expect(selected, ContactListAction.remove);
  });

  test('timeline orders delayed events and retains the time on earlier days',
      () {
    ContactMessage message(String id, int ms) => ContactMessage(
        id: id,
        direction: 'in',
        kind: 'text',
        text: id,
        status: 'received',
        timestamp: ms);
    final entries = [message('late', 2000), message('early', 1000)];
    expect(contactTimeline(entries).map((e) => e.id), ['early', 'late']);
    expect(entries.first.id, 'late');
    expect(contactTimelineTime(DateTime(2020, 1, 1, 9, 7, 3)), '09:07:03');
  });
}
