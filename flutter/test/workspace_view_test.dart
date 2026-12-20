import 'dart:io';
import 'dart:ui' as ui;
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/common/widgets/contact_avatar.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/desktop/pages/workspace_file_drop.dart';
import 'package:flutter_hbb/desktop/pages/workspace_shell.dart' show visibleWorkspaceContacts;
import 'package:flutter_hbb/desktop/pages/workspace_view.dart';
import 'package:flutter_hbb/desktop/pages/contact_list_actions.dart';
import 'package:flutter_hbb/desktop/pages/contact_conversation_view.dart';
import 'package:flutter_hbb/models/contact_model.dart';
import 'package:flutter_hbb/models/contact_groups.dart';
import 'package:flutter_hbb/models/contact_workspace_owner.dart';
import 'package:flutter_hbb/models/folder_sync_model.dart' show SyncTarget;

const hosts = [
  WorkspaceHost(
      id: '521851960',
      name: 'pc9950',
      hostname: 'DESKTOP-9950X',
      addresses: '192.168.0.130',
      platform: 'Windows',
      online: true,
      favorite: true),
  WorkspaceHost(
      id: '802641975',
      name: '户外调试笔记本',
      hostname: 'FIELD-WIN11',
      addresses: '192.168.0.142',
      platform: 'Windows',
      online: true),
  WorkspaceHost(
      id: '370194828',
      name: '构建工作站',
      hostname: 'ubuntu-lab',
      addresses: '192.168.0.108',
      platform: 'Linux',
      online: false),
  WorkspaceHost(
      id: '410790233',
      name: '测试台 04',
      hostname: 'STM32-LAB',
      platform: 'Windows'),
];
final messages = [
  ContactMessage(
      id: 'hello',
      direction: 'in',
      kind: 'text',
      text: '飞控板已接好，串口日志可以读取了。',
      status: 'received',
      timestamp: DateTime(2026, 11, 23, 14, 30).millisecondsSinceEpoch),
  ContactMessage(
      id: 'reply',
      direction: 'out',
      kind: 'text',
      text: '收到，我从这里检查一下启动日志。',
      status: 'sent',
      timestamp: DateTime(2026, 11, 23, 14, 31).millisecondsSinceEpoch),
  ContactMessage(
      id: 'control',
      direction: 'local',
      kind: 'desktop',
      text: '已发起远程桌面；连接结果请查看对应窗口。',
      status: 'requested',
      timestamp: DateTime(2026, 11, 23, 14, 32).millisecondsSinceEpoch),
  ContactMessage(
      id: 'log',
      direction: 'in',
      kind: 'file',
      text: '',
      items: const ['flight-log.bin'],
      size: 1310720,
      status: 'received',
      timestamp: DateTime(2026, 11, 23, 14, 34).millisecondsSinceEpoch),
];
final notes = {
  hosts[0].id: ContactSummary(unread: 2, latest: messages.last),
  hosts[1].id: ContactSummary(
      unread: 1,
      attention: true,
      latest: ContactMessage(
          id: 'event',
          direction: 'in',
          kind: 'event:blocked',
          text: '串口连接中断，等待重新接入',
          status: 'failed',
          timestamp: DateTime(2026, 11, 23, 14, 35).millisecondsSinceEpoch))
};

Widget app(
        {List<WorkspaceHost> data = hosts,
        Map<String, ContactSummary>? summaries,
        ContactGroups groups = const ContactGroups(),
        Brightness brightness = Brightness.light,
        String localVersion = '1.2.345',
        ValueChanged<String>? connect,
        ValueChanged<String>? prepareDesktop,
        ValueChanged<WorkspaceHost>? conversation,
        VoidCallback? received,
        ValueChanged<WorkspaceHost>? openSsh,
        String? Function(String)? syncAccessReason,
        ValueChanged<String>? verifySync,
        void Function(WorkspaceHost, String)? openTerminal,
        Map<String, dynamic>? sshProfiles,
        void Function(WorkspaceHost, ContactListAction)? action,
        void Function(WorkspaceHost, List<String>)? drop,
        bool overview = false,
        Key? boundary}) =>
    MaterialApp(
        theme: ThemeData(brightness: brightness, useMaterial3: false),
        home: RepaintBoundary(
            key: boundary,
            child: WorkspaceView(
              hosts: data,
              summaries: summaries ?? notes,
              syncAccessReason: syncAccessReason,
              onVerifySyncAccess: verifySync,
              groups: groups,
              localId: '104829536',
              localVersion: Future.value(localVersion),
              localReady: true,
              onRefresh: () {},
              onConnect: connect ?? (_) {},
              onPrepareDesktop: prepareDesktop,
              onConversation: conversation ?? (_) {},
              onContactAction: action ?? (_, __) {},
              onFavorite: (_) {},
              onSettings: () {},
              onLocalAccess: () {},
              onOpenReceived: received ?? () {},
              conversationBuilder: (host) => ContactConversationView(
                  key: ValueKey('conversation-${host.id}'),
                  embedded: true,
                  onOpenSsh: () => openSsh?.call(host),
                  onOpenTerminal: (target) => openTerminal?.call(host, target),
                  sshProfiles: sshProfiles,
                  host: host,
                  entries: host.id == hosts.first.id ? messages : const [],
                  onSend: (_) async {},
                  onAttachFiles: () => action?.call(host, ContactListAction.sendFiles),
                  onAttachFolder: () => action?.call(host, ContactListAction.sendFolder),
                  onAccess: () => action?.call(host, ContactListAction.permissions),
                  onOpenReceived: received ?? () {},
                  onOpen: (mode) => action?.call(host, switch(mode) {
                    WorkspaceAction.desktop => ContactListAction.desktop,
                    WorkspaceAction.files => ContactListAction.files,
                    WorkspaceAction.terminal => ContactListAction.terminal,
                  }),
                  onDrop: (paths) => drop?.call(host, paths),
                  onClose: () {}, onMinimize: () {}, onMaximize: () {},
                  sharedBuilder: (_) => const Text('文件传输设置'),
                  hardwareBuilder: (_) => const SizedBox(),
                  connectionBuilder: (_) => const SizedBox(),
                  settingsBuilder: (_) => const SizedBox()),
              syncPage: const SizedBox(),
              startOnOverview: overview,
              sessionsPage: const Text('overview'),
              onDropFiles: drop ?? (_, __) {},
              statusFooter: const Padding(
                  padding: EdgeInsets.all(10),
                  child: Text('连接服务就绪', style: TextStyle(fontSize: 10))),
            )));
Future<void> size(WidgetTester tester, Size value) async {
  tester.view.physicalSize = value;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
}

void main() {
  testWidgets('overview, computers and sync keep the same left navigation', (tester) async {
    await size(tester, const Size(720, 540));
    await tester.pumpWidget(app(overview: true, brightness: Brightness.dark));
    final buttons = [
      for (final key in ['nav-sessions', 'nav-hosts', 'nav-sync', 'workspace-received'])
        find.byKey(ValueKey(key)),
      find.byTooltip('本机访问'),
      find.byTooltip('设置'),
    ];
    List<Rect> positions() => buttons.map(tester.getRect).toList();
    final rail = positions();
    for (var i = 0; i < rail.length; i++) {
      expect(rail[i].center.dx, rail.first.center.dx);
      expect(rail[i].right, lessThanOrEqualTo(66));
      if (i > 0) expect(rail[i].top, greaterThan(rail[i - 1].bottom));
    }
    expect(find.text('overview'), findsOneWidget);
    expect(find.byKey(const ValueKey('host-search')), findsNothing);
    await tester.tap(find.byKey(const ValueKey('nav-hosts')));
    await tester.pumpAndSettle();
    expect(positions(), rail);
    expect(find.byKey(const ValueKey('host-search')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('nav-sessions')));
    await tester.pumpAndSettle();
    expect(find.text('overview'), findsOneWidget);
    expect(positions(), rail);
    await tester.tap(find.byKey(const ValueKey('nav-sync')));
    await tester.pumpAndSettle();
    expect(positions(), rail);
    expect(find.byTooltip('连接概览'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('explicit add and IP search reuse the authentication action', (tester) async {
    await size(tester, const Size(1100, 800));
    final requests = <String>[];
    await tester.pumpWidget(app(data: [], connect: requests.add));
    await tester.tap(find.byTooltip('添加电脑'));
    expect(requests, ['']);
    for (final address in ['192.0.2.9', '2001:db8::9', '[::1]']) {
      await tester.enterText(find.byKey(const ValueKey('host-search')), address);
      await tester.testTextInput.receiveAction(TextInputAction.done);
      await tester.pump();
    }
    expect(requests, ['', '192.0.2.9', '2001:db8::9', '::1']);
    expect(contactConnectionCode('2001:::9'), isNull);
    expect(contactConnectionCode('256.1.1.1'), isNull);
  });
  testWidgets('cached self and sync participant stay out of contacts and cannot be added by code',
      (tester) async {
    await size(tester, const Size(1100, 800));
    const local = '104829536';
    const other = '104829537';
    const known = [
      WorkspaceHost(id: local, name: 'Office', hostname: 'OFFICE', favorite: true),
      WorkspaceHost(id: other, name: 'Office', hostname: 'OFFICE'),
    ];
    const participants = [
      SyncTarget(peer: local, root: 'local', hostname: 'OFFICE'),
      SyncTarget(peer: '104829538', root: 'remote', hostname: 'Laptop'),
    ];
    final challenged = <String>[];
    List<WorkspaceHost> contacts(String id) => visibleWorkspaceContacts(
        id, known, participants, (peer) { challenged.add(peer); return '需要密码'; });
    expect(contacts(''), isEmpty);
    final rows = contacts(local);
    expect(rows.map((h) => h.id), [other, '104829538']);
    expect(challenged, ['104829538']);
    final requests = <String>[];
    await tester.pumpWidget(app(data: rows, connect: requests.add));
    expect(find.byKey(const ValueKey('host-$local')), findsNothing);
    expect(find.byKey(const ValueKey('host-$other')), findsOneWidget);
    await tester.enterText(find.byKey(const ValueKey('host-search')), '104 829 536');
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('quick-connect-submit')), findsNothing);
    expect(requests, isEmpty);
  });

  testWidgets('a sync password challenge stays beside its contact until clicked', (tester) async {
    await size(tester, const Size(1100, 800));
    final opened = <String>[];
    await tester.pumpWidget(app(
        syncAccessReason: (id) => id == hosts[1].id ? '需要密码' : null,
        verifySync: opened.add));
    expect(opened, isEmpty);
    expect(find.descendant(of: find.byKey(ValueKey('host-${hosts[1].id}')),
        matching: find.text('FIELD-WIN11')), findsOneWidget);
    expect(find.byTooltip('需要密码 · 验证文件访问'), findsOneWidget);
    await tester.tap(find.byKey(ValueKey('verify-sync-${hosts[1].id}')));
    await tester.pumpAndSettle();
    expect(opened, [hosts[1].id]);
  });

  testWidgets('standby readiness is shown only for the corresponding computer', (tester) async {
    await size(tester, const Size(1100, 800));
    await tester.pumpWidget(app(data: [
      const WorkspaceHost(id:'ready-1',name:'First',platform:'Windows',standbyTransport:'TCP'),
      const WorkspaceHost(id:'cold-2',name:'Second',platform:'Windows',online:true),
      const WorkspaceHost(id:'ready-3',name:'Third',platform:'Windows',standbyTransport:'Nearlink/IPv6'),
    ]));
    final ready = find.descendant(of:find.byKey(const ValueKey('host-ready-1')), matching:find.text('连接就绪 · TCP'));
    final cold = find.descendant(of:find.byKey(const ValueKey('host-cold-2')), matching:find.text('连接就绪 · TCP'));
    expect(ready, findsOneWidget);
    expect(cold, findsNothing);
    expect(find.text('连接就绪 · IPv6 · nearLink'), findsOneWidget);
  });
  testWidgets('contact menu opens SSH for the clicked computer', (tester) async {
    await size(tester, const Size(1100, 800));
    final opened = <String>[];
    await tester.pumpWidget(app(action: (peer, action) {
      if (action == ContactListAction.ssh) opened.add(peer.id);
    }));
    await tester.longPress(find.byKey(ValueKey('host-${hosts[1].id}')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('SSH 终端'));
    await tester.pumpAndSettle();
    expect(opened, [hosts[1].id]);
  });

  testWidgets('discovery allows text while advanced actions and drops remain gated', (tester) async {
    await size(tester, const Size(1280, 900));
    String? selected;
    await tester.pumpWidget(app(data: const [WorkspaceHost(
        id: '1944831557', name: 'tablet-1b52pbbb',
        addresses: '192.168.0.138', requiresVerification: true)],
        conversation: (host) => selected = host.id));
    await tester.pumpAndSettle();
    expect(find.text('可直接聊天 · 高级功能需验证'), findsOneWidget);
    expect(find.byType(ContactConversationView), findsOneWidget);
    expect(find.byKey(const ValueKey('conversation-composer')), findsOneWidget);
    expect(find.byKey(const ValueKey('conversation-send-file')), findsOneWidget);
    expect(find.byKey(const ValueKey('verify-contact')), findsOneWidget);
    expect(tester.widgetList<WorkspaceFileDrop>(find.byType(WorkspaceFileDrop))
        .every((drop) => drop.verificationRequired), isTrue);
    await tester.tap(find.byKey(const ValueKey('avatar-1944831557')));
    await tester.pump(const Duration(milliseconds: 50));
    await tester.tap(find.byKey(const ValueKey('avatar-1944831557')));
    await tester.pumpAndSettle();
    expect(selected, '1944831557');
    expect(tester.takeException(), isNull);
  });

  testWidgets('incoming contacts can chat but need separate verification for reverse files', (tester) async {
    await size(tester, const Size(1280, 900));
    final sent = <String>[];
    const controller = WorkspaceHost(id: '1187411479', name: 'desktop-tao',
        requiresVerification: true);
    final restored = contactHostFromJson(contactHostJson(controller));
    expect(restored.requiresVerification, isTrue);
    await tester.pumpWidget(app(data: [restored],
        action: (host, action) => sent.add('${host.id}:${action.name}')));
    await tester.pumpAndSettle();
    expect(find.text('可直接聊天 · 高级功能需验证'), findsOneWidget);
    expect(find.byType(ContactConversationView), findsOneWidget);
    final target = tester.widget<WorkspaceFileDrop>(
        find.byKey(const ValueKey('drop-1187411479')));
    target.onPaths(['example.txt']);
    expect(sent, ['1187411479:verify']);
    sent.clear();
    expect(find.byKey(const ValueKey('verify-contact')), findsOneWidget);
    expect(find.byKey(const ValueKey('conversation-send-file')), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('conversation-send-file')));
    expect(sent, ['1187411479:files']);
    expect(find.text('文件传输设置'), findsNothing);
    expect(tester.takeException(), isNull);
  });

  test('online replies expire without inventing an offline event', () {
    var elapsed = Duration.zero;
    final presence = WorkspacePresence(elapsed: () => elapsed);
    expect(presence.status('pc'), isNull);
    presence.record('pc', true);
    elapsed = const Duration(seconds: 44);
    expect(presence.status('pc'), isTrue);
    elapsed = WorkspacePresence.maxAge;
    expect(presence.status('pc'), isNull);
  });

  test('presence requests rotate through all contacts in bounded batches', () {
    final presence = WorkspacePresence();
    final contacts = List.generate(235, (i) => WorkspaceHost(id: '$i', name: '$i'));
    final first = presence.nextQuery(contacts);
    final second = presence.nextQuery(contacts);
    final last = presence.nextQuery(contacts);
    expect([first.length, second.length, last.length], [100, 100, 35]);
    expect([...first, ...second, ...last], contacts.map((h) => h.id).toList());
    expect(presence.nextQuery(contacts), first);
    expect(presence.nextQuery([]), isEmpty);
    expect(presence.nextQuery(contacts.sublist(105, 108)), ['105', '106', '107']);
  });

  test('inbox only notifies on changes and preserves the last complete read',
      () async {
    const valid = '{"contacts":[{"peer":"pc","unread":2}]}';
    var response = valid;
    final owner = ContactWorkspaceOwner(
      hosts: () => hosts,
      open: (_, __) async {},
      openConnection: (_, __) async {},
      refreshHosts: () async {},
      verifyContact: (_) async {},
      readInbox: (_) async => response,
    );
    addTearDown(owner.dispose);
    var changes = 0;
    owner.addListener(() => changes++);
    await Future<void>.delayed(Duration.zero);
    expect(changes, 1);
    for (var i = 0; i < 3; i++) {
      await owner.refresh();
    }
    expect(changes, 1);
    response = '{"contacts":[{"peer":"other"},{}]}';
    await owner.refresh();
    await owner.refresh();
    expect(changes, 2);
    expect(owner.error, isNotNull);
    expect(owner.summaries.keys, ['pc']);
    response = valid;
    await owner.refresh();
    expect(changes, 3);
    expect(owner.error, isNull);
    response = '{"contacts":[{"peer":"pc","error":"read error"},{"peer":"other","unread":4}]}';
    await owner.refresh();
    await owner.refresh();
    expect(changes, 4);
    expect(owner.error, contains('pc'));
    expect(owner.summaries['pc']!.unread, 2);
    expect(owner.summaries['other']!.unread, 4);
    response = '{"contacts":[]}';
    await owner.refresh();
    expect(changes, 5);
    expect(owner.error, isNull);
    expect(owner.summaries, isEmpty);
  });

  testWidgets('reading or filtering a contact never opens a different conversation',
      (tester) async {
    await size(tester, const Size(1100, 850));
    await tester.pumpWidget(app());
    await tester.tap(find.byKey(const ValueKey('filter-3')));
    await tester.pumpAndSettle();
    await tester.pumpWidget(app(summaries: {hosts[1].id: notes[hosts[1].id]!}));
    await tester.pumpAndSettle();
    expect(find.byKey(ValueKey('host-${hosts[0].id}')), findsNothing);
    expect(find.byKey(ValueKey('conversation-${hosts[0].id}')), findsOneWidget);
    await tester.tap(find.byKey(ValueKey('host-${hosts[1].id}')));
    await tester.pumpAndSettle();
    expect(find.byKey(ValueKey('conversation-${hosts[1].id}')), findsOneWidget);
    await tester.pumpWidget(app(data: [hosts.first]));
    await tester.pumpAndSettle();
    expect(find.byType(ContactConversationView), findsNothing);
  });

  testWidgets('group counts, empty groups, collapse and search share the filtered list',
      (tester) async {
    await size(tester, const Size(1100, 850));
    final groups = const ContactGroups().rename(null, 'Lab').rename(null, 'Empty')
        .assign(hosts[0].id, 'Lab').display(true);
    await tester.pumpWidget(app(groups: groups));
    expect(find.byKey(const ValueKey('contact-group-Empty')), findsOneWidget);
    final header = find.byKey(const ValueKey('contact-group-Lab'));
    expect(find.descendant(of: header, matching: find.text('1')), findsOneWidget);
    await tester.tap(header);
    await tester.pumpAndSettle();
    expect(find.byKey(ValueKey('host-${hosts[0].id}')), findsNothing);
    await tester.enterText(find.byKey(const ValueKey('host-search')), hosts[0].name);
    await tester.pumpAndSettle();
    expect(find.byKey(ValueKey('host-${hosts[0].id}')), findsOneWidget);
    expect(find.byKey(const ValueKey('contact-group-Empty')), findsNothing);
  });
  for (final brightness in Brightness.values) {
    testWidgets('contact selection stays distinct from hover (${brightness.name})',
        (tester) async {
      await size(tester, const Size(1100, 800));
      await tester.pumpWidget(app(
          brightness: brightness, groups: const ContactGroups(grouped: true)));
      final row = find.byKey(ValueKey('host-${hosts[1].id}'));
      final avatar = find.byKey(ValueKey('avatar-${hosts[1].id}'));
      final point = tester.getCenter(avatar);
      final mouse = await tester.createGesture(kind: ui.PointerDeviceKind.mouse);
      await mouse.addPointer();
      addTearDown(mouse.removePointer);
      await mouse.moveTo(point);
      await tester.pumpAndSettle();
      final p = DeskPalette.of(tester.element(row));
      expect(Material.of(tester.element(row)), paints..rect(color: p.hover));

      await mouse.down(point);
      await tester.pump();
      await mouse.up();
      await tester.pumpAndSettle();
      expect(tester.getCenter(avatar), point);
      expect(
          Material.of(tester.element(row)),
          paints
            ..rect(color: p.selected)
            ..rrect(color: p.accent));

      final other = find.byKey(ValueKey('host-${hosts.first.id}'));
      await mouse.moveTo(tester.getCenter(other));
      await tester.pumpAndSettle();
      expect(Material.of(tester.element(row)), paints..rrect(color: p.accent));
      expect(Material.of(tester.element(other)), paints..rect(color: p.hover));
    });
  }
  testWidgets('selection prepares a paired Windows route without opening a session', (tester) async {
    await size(tester, const Size(1100, 850));
    final prepared = <String>[];
    final opened = <String>[];
    final data = [hosts[0], hosts[1], hosts[2],
      const WorkspaceHost(id: 'unverified', name: 'Pending', platform: 'Windows', requiresVerification: true),
      const WorkspaceHost(id: 'warm', name: 'Ready', platform: 'Windows', standbyTransport: 'Nearlink')];
    await tester.pumpWidget(app(data: data, prepareDesktop: prepared.add, connect: opened.add));
    expect(prepared, isEmpty);
    for (final host in data.skip(1)) {
      await tester.tap(find.byKey(ValueKey('host-${host.id}')));
      await tester.pumpAndSettle();
    }
    expect(prepared, [hosts[1].id]);
    expect(opened, isEmpty);
  });
  testWidgets(
      'single click selects; double click opens the host conversation without remote control',
      (tester) async {
    await size(tester, const Size(1100, 850));
    final opened = <String>[];
    await tester.pumpWidget(app(conversation: (h) => opened.add(h.id)));
    final avatar = find.byKey(const ValueKey('avatar-521851960'));
    await tester.tap(avatar);
    await tester.pump(const Duration(milliseconds: 350));
    expect(opened, isEmpty);
    expect(find.text('远程控制'), findsNothing);
    await tester.tap(avatar);
    await tester.pump(const Duration(milliseconds: 50));
    await tester.tap(avatar);
    await tester.pumpAndSettle();
    expect(opened, ['521851960']);
    expect(find.text('远程控制'), findsNothing);
    expect(tester.takeException(), isNull);
  });
  testWidgets('embedded history, sync and received files are directly reachable',
      (tester) async {
    await size(tester, const Size(1100, 1000));
    var received = 0;
    await tester.pumpWidget(app(received: () => received++));
    await tester.pumpAndSettle();
    expect(find.text(messages.first.text), findsOneWidget);
    expect(find.text(messages[1].text), findsOneWidget);
    expect(find.text('flight-log.bin'), findsOneWidget);
    expect(find.byKey(const ValueKey('entry-control')), findsOneWidget);
    expect(find.byTooltip('关闭会话'), findsNothing);
    final mouse = await tester.createGesture(kind: ui.PointerDeviceKind.mouse);
    await mouse.addPointer();
    addTearDown(mouse.removePointer);
    for (final key in ['nav-hosts', 'host-521851960', 'conversation-desktop']) {
      await mouse.moveTo(tester.getCenter(find.byKey(ValueKey(key))));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byType(ErrorWidget), findsNothing);
    }
    await tester.tap(find.descendant(
        of: find.byKey(const ValueKey('conversation-send-file')),
        matching: find.byTooltip('更多发送方式')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('文件传输…'));
    await tester.pumpAndSettle();
    expect(find.text('文件传输设置'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
        of: find.byKey(const ValueKey('conversation-send-file')),
        matching: find.byTooltip('更多发送方式')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('打开本机接收目录'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('workspace-received')));
    await tester.pumpAndSettle();
    expect(received, 2);
    await tester.pumpWidget(app(data: const [], received: () => received++));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('workspace-received')));
    expect(received, 3);
  });
  testWidgets('conversation actions always target the displayed contact',
      (tester) async {
    await size(tester, const Size(1100, 850));
    final actions = <(String, ContactListAction)>[];
    void record(WorkspaceHost host, ContactListAction action) =>
        actions.add((host.id, action));
    await tester.pumpWidget(app(action: record));
    Future<void> openMenu(String key, String tooltip) async {
      await tester.tap(find.descendant(
          of: find.byKey(ValueKey(key)), matching: find.byTooltip(tooltip)));
      await tester.pumpAndSettle();
    }

    for (final host in hosts.take(2)) {
      final id = host.id;
      await tester.tap(find.byKey(ValueKey('host-$id')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('conversation-desktop')));
      expect(actions.last, (id, ContactListAction.desktop));
      await openMenu('conversation-send-file', '更多发送方式');
      await tester.tap(find.text('发送文件夹'));
      await tester.pumpAndSettle();
      expect(actions.last, (id, ContactListAction.sendFolder));
      await openMenu('conversation-send-file', '更多发送方式');
      await tester.tap(find.text('文件管理'));
      await tester.pumpAndSettle();
      expect(actions.last, (id, ContactListAction.files));
      await tester.tap(find.byKey(const ValueKey('conversation-send-file')));
      expect(actions.last, (id, ContactListAction.sendFiles));
      await tester.tap(find.byKey(const ValueKey('conversation-terminal')));
      expect(actions.last, (id, ContactListAction.terminal));
      await openMenu('conversation-options', '更多电脑选项');
      await tester.tap(find.text('对本机的访问权限'));
      await tester.pumpAndSettle();
      expect(actions.last, (id, ContactListAction.permissions));
    }
    expect(actions.length, 12);
    expect(find.byKey(const ValueKey('preview-action-conversation')), findsNothing);
    // A presence refresh may reorder hosts; the chosen ID must remain the target.
    await tester.pumpWidget(app(data: hosts.reversed.toList(), action: record));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('conversation-desktop')));
    expect(actions.last, (hosts[1].id, ContactListAction.desktop));
    await tester.pumpWidget(app(data: const [], action: record));
    await tester.pumpAndSettle();
    expect(find.byType(ContactConversationView), findsNothing);
    expect(tester.takeException(), isNull);
  });
  testWidgets('contact search filters and unread badges use real host state',
      (tester) async {
    await size(tester, const Size(1100, 850));
    await tester.pumpWidget(app());
    expect(
        tester
            .widget<ContactAvatar>(
                find.byKey(const ValueKey('avatar-521851960')))
            .unread,
        2);
    await tester.enterText(
        find.byKey(const ValueKey('host-search')), '192.168.0.130');
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('host-521851960')), findsOneWidget);
    expect(find.byKey(const ValueKey('host-802641975')), findsNothing);
    await tester.enterText(find.byKey(const ValueKey('host-search')), '');
    await tester.tap(find.byKey(const ValueKey('filter-1')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('host-370194828')), findsNothing);
    await tester.tap(find.byKey(const ValueKey('filter-3')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('host-521851960')), findsOneWidget);
    expect(find.byKey(const ValueKey('host-410790233')), findsNothing);
  });
  testWidgets(
      'Explorer drop is available on contacts and quick target opens a conversation',
      (tester) async {
    await size(tester, const Size(1100, 850));
    String? target;
    final drops = <String>[];
    await tester.pumpWidget(app(
        connect: (id) => target = id,
        drop: (h, paths) => drops.add('${h.id}:${paths.single}')));
    final drop = tester.widget<WorkspaceFileDrop>(
        find.byKey(const ValueKey('drop-521851960')));
    drop.onPaths([r'C:\test\firmware.bin']);
    expect(drops, [r'521851960:C:\test\firmware.bin']);
    await tester.enterText(
        find.byKey(const ValueKey('host-search')), ' 521 851 960 ');
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();
    expect(target, isNull);
    expect(find.byKey(const ValueKey('host-521851960')), findsOneWidget);
    await tester.enterText(find.byKey(const ValueKey('host-search')), '987654321');
    await tester.pumpAndSettle();
    await tester.tap(find.text('添加这台电脑'));
    expect(target, '987654321');
  });
  testWidgets(
      'home SSH button opens its window and keeps contact search reachable',
      (tester) async {
    await size(tester, const Size(1100, 700));
    final opened = <String>[];
    final terminals = <(String, String)>[];
    await tester.pumpWidget(app(openSsh: (host) => opened.add(host.id),
        openTerminal: (host, endpoint) => terminals.add((host.id, endpoint))));
    Future<void> openTerminalMenu() async {
      await tester.tap(find.descendant(
          of: find.byKey(const ValueKey('conversation-terminal')),
          matching: find.byTooltip('更多终端方式')));
      await tester.pumpAndSettle();
    }

    for (final host in hosts.take(2)) {
      await tester.tap(find.byKey(ValueKey('host-${host.id}')));
      await tester.pumpAndSettle();
      await openTerminalMenu();
      expect(find.text('Windows 终端'), findsOneWidget);
      expect(find.text('WSL 终端'), findsOneWidget);
      await tester.tap(find.text('Windows 终端'));
      await tester.pumpAndSettle();
      await openTerminalMenu();
      await tester.tap(find.text('WSL 终端'));
      await tester.pumpAndSettle();
      expect(terminals.last, (host.id, 'published-wsl'));
      expect(terminals[terminals.length - 2], (host.id, 'published-windows'));
      await openTerminalMenu();
      await tester.tap(find.text('SSH 连接选项'));
      await tester.pumpAndSettle();
      expect(opened.last, host.id);
    }
    expect(find.byKey(const ValueKey('nav-ssh')), findsNothing);
    for (final key in ['nav-library', 'nav-files', 'nav-hardware']) {
      expect(find.byKey(ValueKey(key)), findsNothing);
    }
    for (final text in ['文件工作区', '远程硬件', '连接管理']) {
      expect(find.text(text), findsNothing);
    }
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyK);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pumpAndSettle();
    expect(
        tester
            .widget<TextField>(find.byKey(const ValueKey('host-search')))
            .focusNode!
            .hasFocus,
        isTrue);

    expect(tester.takeException(), isNull);
  });
  testWidgets('terminal offers follow the selected host and the built-in terminal stays available', (tester) async {
    await size(tester, const Size(1100, 850));
    final requests = <(String, String)>[];
    Future<void> openTerminalMenu() async {
      await tester.tap(find.descendant(
          of: find.byKey(const ValueKey('conversation-terminal')),
          matching: find.byTooltip('更多终端方式')));
      await tester.pumpAndSettle();
    }

    await tester.pumpWidget(app(sshProfiles: const {'wsl': {'mode':'direct', 'distribution':'Debian'}},
        openTerminal: (host, target) => requests.add((host.id, target))));
    await openTerminalMenu();
    expect(find.text('Windows 终端'), findsNothing);
    await tester.tap(find.text('WSL · Debian'));
    await tester.pumpAndSettle();
    expect(requests.single, (hosts.first.id, 'published-wsl'));
    await tester.pumpWidget(app(sshProfiles: const {},
        openTerminal: (host, target) => requests.add((host.id, target))));
    await tester.pumpAndSettle();
    await openTerminalMenu();
    expect(find.text('WSL · Debian'), findsNothing);
    expect(find.byKey(const ValueKey('conversation-terminal')), findsOneWidget);
    await tester.tap(find.text('刷新对方提供的终端'));
    await tester.pumpAndSettle();
    expect(requests.last, (hosts.first.id, 'list-profiles'));
  });

  testWidgets('a narrow window opens the selected computer and can return to search', (tester) async {
    await size(tester, const Size(650, 800));
    await tester.pumpWidget(app());
    await tester.tap(find.byKey(ValueKey('host-${hosts[1].id}')));
    await tester.pump(const Duration(milliseconds: 350));
    await tester.pumpAndSettle();
    expect(find.byKey(ValueKey('conversation-${hosts[1].id}')), findsOneWidget);
    await tester.tap(find.text('电脑列表'));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('host-search')), findsOneWidget);
  });

  testWidgets('contact layouts fit narrow and wide windows in both themes',
      (tester) async {
    await size(tester, const Size(640, 600));
    for (final width in [640.0, 1000.0, 1440.0]) {
      tester.view.physicalSize = Size(width, 760);
      for (final brightness in Brightness.values) {
        await tester.pumpWidget(app(brightness: brightness));
        await tester.pumpAndSettle();
        final version = tester.getRect(find.text('v1.2.345'));
        final copy = tester.getRect(find.byIcon(Icons.content_copy_rounded).last);
        expect(version.left, greaterThan(copy.right));
        expect(version.right, closeTo(width - 12, 1));
        expect(version.center.dy, closeTo(copy.center.dy, 1));
        expect(tester.takeException(), isNull, reason: '$width $brightness');
      }
    }
    await tester.pumpWidget(app(data: const [], localVersion: ''));
    await tester.pumpAndSettle();
    expect(find.text('v'), findsNothing);
    expect(find.text('v1.2.345'), findsNothing);
    expect(find.textContaining('正在查找局域网电脑'), findsOneWidget);
  });
  testWidgets('render contact and conversation previews when requested',
      (tester) async {
    final output = Platform.environment['NEARDESK_CONTACTS_PREVIEW'];
    if (output == null) return;
    await tester.runAsync(() async {
      await (FontLoader('Barlow')
            ..addFont(rootBundle.load('assets/fonts/Barlow-Regular.ttf'))
            ..addFont(rootBundle.load('assets/fonts/Barlow-SemiBold.ttf')))
          .load();
      await (FontLoader('MaterialIcons')
            ..addFont(rootBundle.load('fonts/MaterialIcons-Regular.otf')))
          .load();
      for (final entry in {
        'Microsoft YaHei': 'msyh.ttc',
        'Consolas': 'consola.ttf'
      }.entries) {
        final file = File('C:/Windows/Fonts/${entry.value}');
        if (file.existsSync()) {
          await (FontLoader(entry.key)
                ..addFont(Future.value(
                    ByteData.sublistView(await file.readAsBytes()))))
              .load();
        }
      }
    });
    await size(tester, const Size(1260, 900));
    final key = GlobalKey();
    for (final brightness in Brightness.values) {
      await tester.pumpWidget(app(brightness: brightness, boundary: key));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await _capture(tester, key, '$output-contacts-${brightness.name}.png');
      await tester.pumpWidget(const SizedBox.shrink());
      tester.view.physicalSize = const Size(960, 820);
      await tester.pumpWidget(MaterialApp(
          theme: ThemeData(brightness: brightness, useMaterial3: false),
          home: RepaintBoundary(
              key: key,
              child: ContactConversationView(
                  host: hosts[0],
                  entries: messages,
                  onSend: (_) async {},
                  onAttachFiles: () {},
                  onAttachFolder: () {},
                  onAccess: () {},
                  onOpenReceived: () {},
                  onOpen: (_) {},
                  onDrop: (_) {},
                  onClose: () {},
                  onMinimize: () {},
                  onMaximize: () {},
                  sharedBuilder: (_) => const SizedBox(),
                  hardwareBuilder: (_) => const SizedBox(),
                  connectionBuilder: (_) => const SizedBox(),
                  settingsBuilder: (_) => const SizedBox()))));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await _capture(
          tester, key, '$output-conversation-${brightness.name}.png');
      await tester.pumpWidget(const SizedBox.shrink());
      tester.view.physicalSize = const Size(1260, 900);
    }
  });
}

Future<void> _capture(WidgetTester tester, GlobalKey key, String path) =>
    tester.runAsync(() async {
      final image = await (key.currentContext!.findRenderObject()!
              as RenderRepaintBoundary)
          .toImage(pixelRatio: 1);
      final bytes = await image.toByteData(format: ui.ImageByteFormat.png);
      await File(path).writeAsBytes(bytes!.buffer.asUint8List());
      image.dispose();
    });
