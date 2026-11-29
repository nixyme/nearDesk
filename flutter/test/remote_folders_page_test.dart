import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/desktop/pages/remote_folders_page.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_test/flutter_test.dart';

const workstation = WorkspaceHost(id: 'work', name: '工作站', online: true);
const laptop = WorkspaceHost(id: 'laptop', name: '笔记本', online: false);

void main() {
  testWidgets('a bookmark persists and opens only the selected remote folder',
      (tester) async {
    var saved = '';
    final opened = <(String, String)>[];
    Widget view() => MaterialApp(
          home: Scaffold(
            body: RemoteFoldersPage(
              hosts: const [workstation, laptop],
              read: () => saved,
              write: (value) async => saved = value,
              open: (peer, root) async => opened.add((peer, root)),
            ),
          ),
        );
    await tester.pumpWidget(view());
    await tester.tap(find.text('添加远程目录'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), 'relative');
    await tester.tap(find.text('添加'));
    await tester.pumpAndSettle();
    expect(find.textContaining('完整目录路径'), findsOneWidget);
    expect(saved, isEmpty);
    const root = r'D:\项目资料\large archives';
    await tester.enterText(find.byType(TextField), root);
    await tester.tap(find.text('添加'));
    await tester.pumpAndSettle();
    expect(jsonDecode(saved), [
      {'peer': 'work', 'root': root}
    ]);
    expect(opened, isEmpty);

    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(view());
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('浏览远程目录'));
    await tester.pump();
    expect(opened, [('work', root)]);
    await tester.tap(find.byTooltip('移除收藏'));
    await tester.pumpAndSettle();
    expect(jsonDecode(saved), isEmpty);
    expect(opened, hasLength(1));
  });

  testWidgets('a removed contact cannot be opened through an old bookmark',
      (tester) async {
    final raw = jsonEncode([
      {'peer': 'removed', 'root': '/srv/docs'}
    ]);
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: RemoteFoldersPage(
                hosts: const [],
                read: () => raw,
                write: (_) async {},
                open: (_, __) async => fail('removed contact opened')))));
    final button = tester
        .widget<IconButton>(find.widgetWithIcon(IconButton, Icons.folder_open));
    expect(button.onPressed, isNull);
    expect(find.text('/srv/docs'), findsOneWidget);
    expect(find.byTooltip('移除收藏'), findsOneWidget);
  });

  testWidgets('an invalid saved record is preserved and can be reread',
      (tester) async {
    var raw = '{';
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: RemoteFoldersPage(
                hosts: const [workstation],
                read: () => raw,
                write: (_) async => fail('invalid records overwritten'),
                open: (_, __) async {}))));
    expect(find.textContaining('无法读取收藏的远程目录'), findsOneWidget);
    raw = '[]';
    await tester.tap(find.text('重试'));
    await tester.pumpAndSettle();
    expect(find.textContaining('无法读取收藏的远程目录'), findsNothing);
  });
}
