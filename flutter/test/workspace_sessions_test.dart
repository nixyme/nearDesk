import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/desktop/pages/workspace_sessions.dart';
import 'package:flutter_hbb/models/folder_sync_model.dart';
import 'package:flutter_hbb/models/server_model.dart';

Client connection(int number, String peer, String name) =>
    Client(number, true, false, false, name, peer, false, false, false)
      ..isTerminal = true;

Widget page(List<Client> clients, {List<WorkspaceHost> hosts = const [],
    List<SyncTarget> shared = const []}) => MaterialApp(home: Scaffold(
        body: WorkspaceSessions(clients: clients, hosts: hosts, folderPeers: shared)));

void main() {
  testWidgets('incoming sessions identify the computer, user and kind of access',
      (tester) async {
    final payload = connection(1, '123456', 'Admin').toJson()
      ..['hostname'] = 'desktop-9950x';
    final client = Client.fromJson(payload);
    await tester.pumpWidget(page([client], hosts: const [
      WorkspaceHost(id: '123456', name: '办公室别名', hostname: 'previous-host'),
    ]));
    expect(find.text('访问本机的会话'), findsOneWidget);
    expect(find.text('desktop-9950x'), findsOneWidget);
    expect(find.text('设备 ID  123456'), findsOneWidget);
    expect(find.text('对方名称  Admin'), findsOneWidget);
    expect(find.text('终端'), findsOneWidget);
    expect(find.text('断开连接'), findsOneWidget);
    expect(find.text('1 条已连接'), findsOneWidget);
  });

  testWidgets('older clients use the matching contact or shared hostname',
      (tester) async {
    final legacy = connection(1, '123456', '123456').toJson()..remove('hostname');
    final client = Client.fromJson(legacy);
    final ended = connection(2, '654321', 'Admin')..disconnected = true;
    await tester.pumpWidget(page([client, ended], hosts: const [
      WorkspaceHost(id: '123456', name: '办公室别名', hostname: 'saved-desktop'),
    ], shared: const [
      SyncTarget(peer: '654321', root: '/work', hostname: 'shared-laptop'),
    ]));
    expect(find.text('saved-desktop'), findsOneWidget);
    expect(find.text('shared-laptop'), findsOneWidget);
    expect(find.text('设备 ID  654321'), findsOneWidget);
    expect(find.text('1 条已连接 · 1 条已结束'), findsOneWidget);
    expect(find.text('移除记录'), findsOneWidget);
    expect(find.text('对方名称  123456'), findsNothing);
  });

  testWidgets('unresolved names and an empty list explain what is known',
      (tester) async {
    final client = connection(1, '123456', 'Admin')..hostname = '123 456';
    await tester.pumpWidget(page([client], shared: const [
      SyncTarget(peer: '123456', root: '/work', hostname: 'first'),
      SyncTarget(peer: '123456', root: '/other', hostname: 'second'),
    ]));
    expect(find.text('主机名未知'), findsOneWidget);
    expect(find.text('设备 ID  123456'), findsOneWidget);
    await tester.pumpWidget(page([]));
    expect(find.text('当前没有电脑连接本机'), findsOneWidget);
    expect(find.textContaining('要访问其他电脑'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });
}
