import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/desktop/pages/sync_folders_page.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/desktop/pages/workspace_view.dart';
import 'package:flutter_hbb/models/folder_sync_model.dart';

class Run extends FolderSyncRun {
  final done = Completer<Map<String, dynamic>>();
  @override
  Future<Map<String, dynamic>> get result => done.future;
  @override
  void cancel() {}
}

const hosts = [
  WorkspaceHost(
      id: 'one',
      name: 'pc9950',
      hostname: 'DESKTOP-9950X',
      addresses: '192.168.0.130',
      online: true),
  WorkspaceHost(
      id: 'two',
      name: '户外笔记本',
      hostname: 'FIELD-WIN11',
      addresses: '192.168.0.142',
      online: true),
];

SyncFolder folder(
        {String owner = 'me',
        bool paused = true,
        List<SyncTarget>? participants}) =>
    SyncFolder(
        id: 'team',
        name: '团队资料',
        owner: owner,
        revision: 1,
        mode: 'both',
        interval: 60,
        paused: paused,
        participants: participants ??
            [
              SyncTarget(peer: 'me', root: Directory.systemTemp.path),
              const SyncTarget(peer: 'one', root: r'C:\Sync\Team'),
              const SyncTarget(peer: 'two', root: r'D:\Sync\Team'),
            ]);

FolderSyncModel model(Future<String> Function() read,
        {FolderSyncRun Function(FolderPair)? execute}) =>
    FolderSyncModel(
        read: read,
        write: (_, __, ___) async {},
        execute: execute ?? (_) => Run(),
        localId: () => 'me');

Widget page(FolderSyncModel model,
        {Future<void> Function(String) openFolder = openLocalSyncFolder,
        List<WorkspaceHost> devices = hosts}) => MaterialApp(
    theme: DeskTokens.theme(ThemeData.light()),
    home: Scaffold(body: SyncFoldersPage(
        model: model, hosts: devices, openFolder: openFolder)));

void main() {
  testWidgets('a folder-only participant uses its shared hostname for verification',
      (tester) async {
    final shared = folder(participants: const [
      SyncTarget(peer: 'me', root: r'C:\Team'),
      SyncTarget(peer: '1500395235', root: r'D:\tmp3', hostname: 'desktop-kj27al7'),
    ]);
    final m = model(() async => jsonEncode([shared.toJson()]));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    final opened = <String>[];
    await tester.pumpWidget(MaterialApp(
        theme: DeskTokens.theme(ThemeData.light()),
        home: Scaffold(body: SyncFoldersPage(model: m, hosts: const [],
            syncAccessReason: (_) => '需要密码',
            onVerifySyncAccess: (id, root) async => opened.addAll([id, root])))));
    expect(find.text('desktop-kj27al7'), findsOneWidget);
    expect(opened, isEmpty);
    final verify = find.text('验证文件访问');
    await tester.ensureVisible(verify);
    await tester.tap(verify);
    await tester.pump();
    expect(opened, ['1500395235', r'D:\tmp3']);
  });

  for (final owner in ['me', 'one']) {
    testWidgets('a paused folder opens this device\'s root with owner $owner',
        (tester) async {
      final record = folder(owner: owner);
      final m = model(() async => jsonEncode([record.toJson()]));
      addTearDown(m.dispose);
      await m.load(schedule: false);
      final opened = <String>[];
      await tester.pumpWidget(page(m, devices: const [], openFolder: (root) async {
        opened.add(root);
      }));
      await tester.tap(find.byKey(const ValueKey('open-sync-folder-team')));
      await tester.pump();
      expect(opened, [record.targetFor('me')!.root]);
      expect(find.text(record.targetFor('me')!.root), findsOneWidget);
    });
  }

  testWidgets('a folder without a local root offers no local open action',
      (tester) async {
    final m = model(() async => jsonEncode([
      folder(participants: const [
        SyncTarget(peer: 'one', root: r'C:\Sync\Team'),
        SyncTarget(peer: 'two', root: r'D:\Sync\Team'),
      ]).toJson()
    ]));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    expect(find.text('本机不在该同步文件夹中'), findsOneWidget);
    expect(find.byKey(const ValueKey('open-sync-folder-team')), findsNothing);
  });

  test('opening a missing sync directory preserves its absence', () async {
    final temporary = await Directory.systemTemp.createTemp('neardesk-sync-open-');
    addTearDown(() => temporary.delete(recursive: true));
    final missing = Directory('${temporary.path}${Platform.pathSeparator}unplugged');
    final opened = <String>[];
    Future<void> launch(String root) async => opened.add(root);
    await expectLater(openLocalSyncFolder(missing.path, launch: launch),
        throwsA(isA<FileSystemException>()));
    expect(await missing.exists(), isFalse);
    expect(opened, isEmpty);
    await openLocalSyncFolder(temporary.path, launch: launch);
    expect(opened, [temporary.path]);
  });

  testWidgets('each remote directory opens with its registered peer and exact path',
      (tester) async {
    final m = model(() async => jsonEncode([folder().toJson()]));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    final opened = <(String, String)>[];
    await tester.pumpWidget(MaterialApp(
        theme: DeskTokens.theme(ThemeData.light()),
        home: Scaffold(body: SyncFoldersPage(model: m, hosts: hosts,
            openRemoteFolder: (peer, path) async => opened.add((peer, path))))));
    await tester.pumpAndSettle();
    final browse = find.text('浏览远端目录');
    expect(browse, findsNWidgets(2));
    for (var i = 0; i < 2; i++) {
      await tester.ensureVisible(browse.at(i));
      await tester.tap(browse.at(i));
      await tester.pumpAndSettle();
    }
    expect(opened, [('one', r'C:\Sync\Team'), ('two', r'D:\Sync\Team')]);
  });

  testWidgets('the page lists the folder, every computer and its directory',
      (tester) async {
    final m = model(() async => jsonEncode([folder().toJson()]));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    await tester.pumpAndSettle();
    expect(find.text('同步盘'), findsOneWidget);
    expect(find.text('团队资料'), findsOneWidget);
    expect(find.textContaining('共 3 台电脑'), findsOneWidget);
    expect(find.text(Directory.systemTemp.path),
        findsOneWidget);
    expect(find.textContaining('DESKTOP-9950X'), findsWidgets);
    expect(find.textContaining(r'C:\Sync\Team'), findsOneWidget);
    expect(find.textContaining('FIELD-WIN11'), findsWidgets);
    expect(find.textContaining(r'D:\Sync\Team'), findsOneWidget);
    expect(find.text('已暂停'), findsWidgets);
    expect(tester.takeException(), isNull);
  });

  testWidgets('the empty state opens a dialog that adds computers and roots',
      (tester) async {
    final m = model(() async => '');
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    await tester.pumpAndSettle();
    expect(find.text('还没有同步文件夹'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('new-sync-folder-empty')));
    await tester.pumpAndSettle();
    expect(find.text('添加工作目录'), findsWidgets);
    expect(find.text('参与同步的电脑'), findsOneWidget);
    expect(find.byKey(const ValueKey('sync-host-one')), findsOneWidget);
    expect(find.byKey(const ValueKey('sync-host-two')), findsOneWidget);
    expect(find.byKey(const ValueKey('sync-root-one')), findsNothing);
    await tester.tap(find.byKey(const ValueKey('sync-host-one')));
    await tester.pumpAndSettle();
    expect(find.byKey(const ValueKey('sync-root-one')), findsOneWidget);
    expect(find.byKey(const ValueKey('sync-root-two')), findsNothing);
    await tester.enterText(find.byKey(const ValueKey('sync-folder-local')),
        Directory.systemTemp.path);
    await tester.pumpAndSettle();
    final useLocal = find.text('使用本机路径');
    await tester.ensureVisible(useLocal);
    await tester.tap(useLocal);
    expect(tester.widget<TextField>(find.byKey(const ValueKey('sync-root-one')))
        .controller!.text, Directory.systemTemp.path);
    expect(find.byKey(const ValueKey('save-sync-folder')), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('a running round shows both directions and the final counts',
      (tester) async {
    final run = Run();
    final m = model(
        () async => jsonEncode([
              folder(owner: 'other', paused: false, participants: const [
                SyncTarget(peer: 'me', root: r'C:\Sync\Me'),
                SyncTarget(peer: 'one', root: r'C:\Sync\Team'),
              ]).toJson()
            ]),
        execute: (_) => run);
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    m.tick();
    await tester.pump();
    run.onProgress!(1536 * 1024, 256 * 1024, 1024, 4096);
    await tester.pump();
    expect(find.text('上传 1.50 MB/s'), findsOneWidget);
    expect(find.text('下载 256.00 KB/s'), findsOneWidget);
    expect(find.text('已同步（含复用） 1.00 KB / 4.00 KB · 25%'),
        findsOneWidget);
    run.done.complete({'sent': 1, 'received': 1});
    await tester.pump();
    expect(find.textContaining('同步已完成 · 发送 1 · 接收 1'), findsWidgets);
    expect(find.byType(LinearProgressIndicator), findsNothing);
    expect(run.onProgress, isNull);
    expect(tester.takeException(), isNull);
  });

  testWidgets('an offline laptop leaves the two successful peers visible',
      (tester) async {
    var now = DateTime(2026, 11, 29, 7, 25, 21);
    var offline = false;
    final record = folder(owner: 'one', paused: false, participants: const [
      SyncTarget(peer: 'me', root: r'E:\tmp2'),
      SyncTarget(peer: 'one', root: r'D:\tmp3'),
      SyncTarget(peer: 'two', root: r'D:\tmp3'),
      SyncTarget(peer: 'three', root: r'D:\tmp3', hostname: 'laptop-285h'),
    ]);
    final m = FolderSyncModel(read: () async => jsonEncode([record.toJson()]),
        write: (_, __, ___) async {}, localId: () => 'me', now: () => now,
        execute: (pair) {
          if (offline && pair.peer == 'three') {
            throw StateError('Connection Error：Remote desktop is offline');
          }
          return Run()..done.complete({});
        });
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    m.tick();
    await tester.pump();
    offline = true;
    now = DateTime(2026, 11, 29, 8, 38, 29);
    m.tick();
    await tester.pump();
    expect(find.text('2 台已同步 · 1 台待上线'), findsOneWidget);
    expect(find.text('等待这台电脑上线后同步'), findsOneWidget);
    expect(find.text('上次成功  今天 08:38:29'), findsNWidgets(2));
    expect(find.text('上次成功  今天 07:25:21'), findsOneWidget);
    expect(find.text('上次全部同步成功  今天 07:25:21'), findsOneWidget);
    expect(find.textContaining('发送 0'), findsNothing);
    expect(find.textContaining('Bad state'), findsNothing);
    expect(find.textContaining('Remote desktop is offline'), findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('a protected batch shows its automatic recheck without a sync button',
      (tester) async {
    final m = model(() async => jsonEncode([
          folder(owner: 'one', paused: false, participants: const [
            SyncTarget(peer: 'me', root: r'C:\Sync\Me'),
            SyncTarget(peer: 'one', root: r'C:\Sync\Team'),
          ]).toJson()
        ]), execute: (_) => Run()..done.complete({
          'held': 15, 'recheck': true, 'sample': ['docs/a']
        }));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    m.tick();
    await tester.pumpWidget(page(m));
    await tester.pump();
    expect(find.textContaining('已保护 15 项，后台会自动复查'), findsOneWidget);
    expect(find.text('按本机清单同步这一台'), findsNothing);
    expect(find.byTooltip('立即同步'), findsNothing);
    expect(find.textContaining('同步已完成'), findsNothing);
  });

  testWidgets('sharing settings belong to the owner while local files open normally',
      (tester) async {
    final m = model(() async => jsonEncode([
          folder(owner: 'one').copyWith(mode: 'send').toJson()
        ]));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    await tester.pumpAndSettle();
    expect(find.text('设置由创建者管理'), findsOneWidget);
    expect(find.byKey(const ValueKey('open-sync-folder-team')), findsOneWidget);
    expect(find.textContaining('由 DESKTOP-9950X 共享'), findsOneWidget);
    expect(find.textContaining('仅接收'), findsOneWidget);
    expect(find.text('与创建者电脑同步'), findsOneWidget);
    expect(find.byTooltip('同步设置'), findsNothing);
    expect(find.byTooltip('重命名'), findsNothing);
    expect(find.byTooltip('移除同步文件夹（保留文件）'), findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('the owner can rename a sync folder from the card header and settings dialog',
      (tester) async {
    String? saved = jsonEncode([folder().toJson()]);
    final m = FolderSyncModel(
        read: () async => saved ?? '',
        write: (records, _, __) async => saved = records,
        execute: (_) => Run(),
        localId: () => 'me');
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey('rename-sync-folder-team')));
    await tester.pumpAndSettle();
    await tester.enterText(
        find.byKey(const ValueKey('rename-sync-folder-input')), '固件主目录');
    await tester.tap(find.byKey(const ValueKey('confirm-rename-sync-folder')));
    await tester.pumpAndSettle();
    expect(find.text('固件主目录'), findsOneWidget);
    expect((jsonDecode(saved!) as List).single['name'], '固件主目录');

    await tester.tap(find.byTooltip('同步设置'));
    await tester.pumpAndSettle();
    final nameField = find.byKey(const ValueKey('sync-folder-name'));
    expect(nameField, findsOneWidget);
    await tester.enterText(nameField, 'Firmware');
    final saveButton =
        tester.widget<FilledButton>(find.byKey(const ValueKey('save-sync-folder')));
    await tester.runAsync(saveButton.onPressed! as Future<void> Function());
    await tester.pumpAndSettle();
    expect(find.text('Firmware'), findsOneWidget);
    expect((jsonDecode(saved!) as List).single['name'], 'Firmware');
  });

  testWidgets('the local drive stays primary and bookmarks open separately',
      (tester) async {
    final m = model(() async => jsonEncode([folder(paused: false).toJson()]));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(MaterialApp(
        theme: DeskTokens.theme(ThemeData.light()),
        home: Scaffold(body: SyncFoldersPage(
            model: m,
            hosts: [hosts.first.withOnline(false)],
            remoteBookmarks: (_) => const Text('已收藏的远端目录')))));
    expect(find.text('打开本机目录'), findsOneWidget);
    expect(find.text('等待这台电脑上线后同步'), findsOneWidget);
    expect(find.text('已收藏的远端目录'), findsNothing);
    await tester.tap(find.text('远程收藏'));
    await tester.pumpAndSettle();
    expect(find.text('已收藏的远端目录'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    expect(find.text('打开本机目录'), findsOneWidget);
  });

  testWidgets('new work folders sync deletes and existing opt-outs stay off',
      (tester) async {
    final old = folder().copyWith(deletions: false, mode: 'send');
    final m = model(() async => jsonEncode([old.toJson()]));
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    await tester.tap(find.byKey(const ValueKey('new-sync-folder')));
    await tester.pumpAndSettle();
    final options = find.byKey(const ValueKey('sync-folder-options'));
    await tester.ensureVisible(options);
    await tester.tap(find.text('同步选项'));
    await tester.pumpAndSettle();
    final setting = find.widgetWithText(CheckboxListTile, '同步删除');
    expect(tester.widget<CheckboxListTile>(setting).value, isTrue);
    expect(find.widgetWithText(DropdownButtonFormField<String>, '双向同步'),
        findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('同步设置'));
    await tester.pumpAndSettle();
    await tester.ensureVisible(options);
    await tester.tap(find.text('同步选项'));
    await tester.pumpAndSettle();
    expect(tester.widget<CheckboxListTile>(setting).value, isFalse);
    expect(find.widgetWithText(DropdownButtonFormField<String>, '仅发送'),
        findsOneWidget);
  });

  test('records saved before deletion settings retain their original behavior', () {
    expect(folder().deletions, isTrue);
    final legacy = folder().toJson()..remove('deletions');
    expect(SyncFolder.fromJson(legacy).deletions, isFalse);
  });

  testWidgets('three computers can share a work folder using default options',
      (tester) async {
    String? saved;
    final m = FolderSyncModel(
        read: () async => saved ?? '',
        write: (records, _, __) async => saved = records,
        execute: (_) => Run(),
        localId: () => 'me');
    addTearDown(m.dispose);
    await m.load(schedule: false);
    await tester.pumpWidget(page(m));
    await tester.tap(find.byKey(const ValueKey('new-sync-folder-empty')));
    await tester.pumpAndSettle();
    final local = Directory.systemTemp.path;
    await tester.enterText(find.byKey(const ValueKey('sync-folder-local')), local);
    for (final peer in ['one', 'two']) {
      final checkbox = find.byKey(ValueKey('sync-host-$peer'));
      await tester.ensureVisible(checkbox);
      await tester.tap(checkbox);
      await tester.pumpAndSettle();
      final target = find.byKey(ValueKey('sync-root-$peer'));
      await tester.ensureVisible(target);
      await tester.enterText(target, '/projects/$peer');
    }
    final button = tester.widget<FilledButton>(
        find.byKey(const ValueKey('save-sync-folder')));
    await tester.runAsync(button.onPressed! as Future<void> Function());
    await tester.pump(const Duration(milliseconds: 400));
    final stored = SyncFolder.fromJson((jsonDecode(saved!) as List).single);
    expect(stored.name, Directory.systemTemp.uri.pathSegments.lastWhere((s) => s.isNotEmpty));
    expect(stored.mode, 'both');
    expect(stored.deletions, isTrue);
    expect(stored.participants, [
      SyncTarget(peer: 'me', root: local),
      const SyncTarget(peer: 'one', root: '/projects/one', hostname: 'DESKTOP-9950X'),
      const SyncTarget(peer: 'two', root: '/projects/two', hostname: 'FIELD-WIN11'),
    ]);
  });

  testWidgets('the left rail switches between the computer list and sync page',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
        theme: DeskTokens.theme(ThemeData.light()),
        home: WorkspaceView(
            hosts: const [],
            localId: 'local',
            localReady: true,
            onRefresh: () {},
            onConnect: (_) {},
            onConversation: (_) {},
            onFavorite: (_) {},
            onSettings: () {},
            onLocalAccess: () {},
            onOpenReceived: () {},
            conversationBuilder: (_) => const SizedBox(),
            syncPage: const Text('SYNC PAGE'),
            sessionsPage: const SizedBox(),
            statusFooter: const SizedBox())));
    await tester.pumpAndSettle();
    expect(find.text('电脑'), findsWidgets);
    expect(find.text('SYNC PAGE'), findsNothing);
    await tester.tap(find.byKey(const ValueKey('nav-sync')));
    await tester.pumpAndSettle();
    expect(find.text('SYNC PAGE'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('nav-hosts')));
    await tester.pumpAndSettle();
    expect(find.text('SYNC PAGE'), findsNothing);
    expect(find.text('电脑'), findsWidgets);
    expect(tester.takeException(), isNull);
  });
}
