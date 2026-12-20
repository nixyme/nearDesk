import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/desktop/pages/connection_art.dart';
import 'package:flutter_hbb/desktop/pages/connection_map.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/desktop/pages/workspace_sessions.dart';
import 'package:flutter_hbb/desktop/pages/workspace_view.dart';
import 'package:flutter_hbb/models/cm_file_model.dart';
import 'package:flutter_hbb/models/connection_path.dart';
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/model.dart' show FFI;
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_hbb/models/workspace_connections.dart';
import 'package:flutter_test/flutter_test.dart';

class _Receiver extends Fake implements FFI {}

void main() {
  test('only file clients can report sync, including a restored snapshot', () {
    final data = Client(1, true, true, false, '', '1', false, false, false)
        .toJson()
      ..remove('is_folder_sync');
    expect(Client.fromJson(data).isFolderSync, isFalse);
    data['is_folder_sync'] = true;
    expect(
        Client.fromJson(Client.fromJson(data).toJson()).isFolderSync, isTrue);
    data['is_file_transfer'] = false;
    expect(Client.fromJson(data).isFolderSync, isFalse);
  });

  test('sync failures retire only the finished round on that peer', () async {
    final connections = WorkspaceConnections();
    final done = Completer<void>();
    final running = connections.trackFolderSync('one', 'host', () => done.future,
        path: const ConnectionPath('TCP/IPv4', direct: true));
    await expectLater(
        connections.trackFolderSync<void>('two', 'host', () async {
          throw StateError('connection closed');
        }),
        throwsStateError);
    expect(connections.sessions.single.id, 'one');
    expect(connections.sessions.single.path!.label, 'IPv4 直连 · TCP');
    done.complete();
    await running;
    expect(connections.sessions, isEmpty);
  });

  test(
      'one window cannot remove another window’s session and file paths stay local',
      () async {
    final connections = WorkspaceConnections();
    final jobs = StreamController<List<JobProgress>>(sync: true);
    final report = SessionReporter('test', 'host', SessionKind.files,
        jobs: jobs.stream, send: (data) async => connections.update(47, data));
    report.phase(SessionPhase.verifying);
    expect(connections.sessions.single.connected, isFalse);
    report.phase(SessionPhase.connected, direct: true);
    jobs.add([
      JobProgress()
        ..state = JobState.inProgress
        ..type = JobType.transfer
        ..jobName = '/parent/file.txt'
        ..totalSize = 100
        ..finishedSize = 37
    ]);
    expect(connections.sessions.single.progress, .37);
    expect(connections.sessions.single.transfer, '发送 file.txt');
    connections.update(24, {
      'id': 'test',
      'peer': 'host',
      'phase': 'connected',
      'kind': 'desktop'
    });
    report.close();
    expect(connections.sessions.single.window, 24);
    connections.removeWindow(24);
    expect(connections.sessions, isEmpty);
    await jobs.close();
  });
  testWidgets(
      'pending, read-only and simultaneous outgoing sessions adapt to window width',
      (tester) async {
    final sample = Platform.environment['ND_MAP_PREVIEW'];
    if (sample != null) {
      await tester.runAsync(() async {
        for (final entry in {
          DeskTokens.fontFamily: ['segoeui.ttf', 'segoeuib.ttf'],
          'Consolas': ['consola.ttf', 'consolab.ttf'],
          'Microsoft YaHei UI': ['msyh.ttc', 'msyhbd.ttc'],
          'Ahem': ['msyh.ttc', 'msyhbd.ttc']
        }.entries) {
          final loader = FontLoader(entry.key);
          for (final name in entry.value) {
            loader.addFont(File('C:/Windows/Fonts/$name')
                .readAsBytes()
                .then((bytes) => ByteData.sublistView(bytes)));
          }
          await loader.load();
        }
        await (FontLoader('MaterialIcons')
              ..addFont(rootBundle.load('fonts/MaterialIcons-Regular.otf')))
            .load();
      });
    }
    final model = WorkspaceConnections();
    model.update(1, {
      'peer': '1',
      'id': 'a',
      'kind': 'desktop',
      'phase': 'connected',
      'delay': 18,
      'streamType': 'Nearlink/IPv6',
      'direct': true
    });
    model.update(2, {
      'peer': '1',
      'id': 'b',
      'kind': 'files',
      'phase': 'connected',
      'transfer': '接收 设计稿.zip',
      'streamType': 'UDP/IPv4',
      'direct': true,
      'progress': .68
    });
    model.update(3, {
      'peer': '2',
      'id': 'c',
      'kind': 'terminal',
      'phase': 'connected',
      'delay': 6,
      'streamType': 'TCP/IPv4',
      'direct': true
    });
    final pending =
        Client(1, false, false, false, '', '634128705', true, false, false)
          ..hostname = '林晓的笔记本';
    final viewer =
        Client(2, true, false, false, '', '852712044', false, false, false)
          ..streamType = 'WebRTC/IPv6'
          ..hostname = '会议室平板';
    final incoming = [pending, viewer];
    final fileModel = CmFileModel(WeakReference(_Receiver()));
    final key = GlobalKey();
    final view = tester.view;
    view.devicePixelRatio = 1;
    addTearDown(view.resetPhysicalSize);
    addTearDown(view.resetDevicePixelRatio);
    var newCount = 0;
    const hosts = [
      WorkspaceHost(id: '1', name: '办公室电脑'),
      WorkspaceHost(id: '2', name: '开发主机')
    ];
    const localId = '507281436';
    Future<void> render(double width,
        {bool approve = true, bool dark = true}) async {
      view.physicalSize = Size(width, width < 766 ? 800 : 620);
      await tester.pumpWidget(MaterialApp(
          theme: ThemeData(
              brightness: dark ? Brightness.dark : Brightness.light,
              useMaterial3: false),
          home: Scaffold(
              body: RepaintBoundary(
                  key: key,
                  child: WorkspaceView(
                      hosts: hosts,
                      localReady: true,
                      localId: localId,
                      onRefresh: () {},
                      onConnect: (_) {},
                      onConversation: (_) {},
                      onFavorite: (_) {},
                      onSettings: () {},
                      onLocalAccess: () {},
                      onOpenReceived: () {},
                      conversationBuilder: (_) => const SizedBox.shrink(),
                      syncPage: const SizedBox.shrink(),
                      statusFooter: const Text('可连接'),
                      startOnOverview: true,
                      sessionCount:
                          incoming.where((c) => !c.disconnected).length,
                      sessionsPage: WorkspaceSessions(
                          clients: incoming,
                          fileModel: fileModel,
                          hosts: hosts,
                          localReady: true,
                          localId: localId,
                          onNew: () => newCount++,
                          onViewOnly: (c) async {},
                          allowApproval: approve,
                          connections: model))))));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      expect(find.byType(NearDeskBrandMark), findsOneWidget);
      expect(
          tester.getRect(find.byKey(const ValueKey('nav-sessions'))).right,
          lessThanOrEqualTo(
              tester.getTopLeft(find.byType(WorkspaceSessions)).dx));
    }

    Future<void> capture(String name) async {
      if (sample == null) return;
      await tester.runAsync(() async {
        final image = await (key.currentContext!.findRenderObject()!
                as RenderRepaintBoundary)
            .toImage(pixelRatio: 1.5);
        final data = await image.toByteData(format: ui.ImageByteFormat.png);
        await File('$sample-$name.png')
            .writeAsBytes(data!.buffer.asUint8List());
        image.dispose();
      });
    }

    for (final (width, dark) in [
      (1090.0, true),
      (1090.0, false),
      (800.0, true),
      (766.0, true),
      (700.0, false),
      (386.0, true),
    ]) {
      await render(width, dark: dark);
      expect(find.text('仅允许查看'), findsOneWidget);
      expect(find.text('允许控制'), findsOneWidget);
      expect(find.text('仅可查看屏幕'), findsOneWidget);
      expect(find.text('IPv6 直连 · nearLink'), findsOneWidget);
      expect(find.text('IPv4 直连 · UDP'), findsOneWidget);
      expect(find.text('IPv6 直连 · WebRTC'), findsOneWidget);
      expect(find.text('IPv4 直连 · TCP'), findsOneWidget);
      expect(find.text('办公室电脑'), findsOneWidget);
      expect(find.text('68%'), findsOneWidget);
      final mode = dark ? 'dark' : 'light';
      await capture('$mode-${width.toInt()}');
    }
    await render(970, approve: false);
    expect(find.text('允许控制'), findsNothing);
    expect(find.text('仅允许查看'), findsNothing);
    await tester.tap(find.text('新建连接'));
    expect(newCount, 1);
    model.removeWindow(1);
    await tester.pump();
    expect(find.text('断开桌面'), findsNothing);
    expect(find.text('68%'), findsOneWidget);
    ConnectionMap map() =>
        tester.widget<ConnectionMap>(find.byType(ConnectionMap));
    expect(map().outgoing,
        [ConnectionLine.none, ConnectionLine.files, ConnectionLine.live]);
    final outgoing = find.byKey(const ValueKey('out-1'));
    expect(tester.getSize(outgoing).height, lessThan(60));
    model.update(1, {
      'peer': '1',
      'id': 'a',
      'kind': 'desktop',
      'phase': 'connected',
      'delay': 2,
      'direct': true
    });
    await tester.pump();
    expect(map().outgoing[1], ConnectionLine.live);
    expect(tester.getCenter(find.text('断开桌面')).dy,
        lessThan(tester.getCenter(find.text('68%')).dy));
    model.removeWindow(2);
    model.removeWindow(3);
    final files = Client(3, true, true, false, '测试用户', '1', false, false, false)
      ..streamType = 'Nearlink/IPv6'
      ..hostname = '办公室电脑';
    final mixed = Client(4, true, true, false, '', '2', false, false, false)
      ..hostname = '林晓的笔记本';
    final control = Client(5, true, false, false, '', '2', true, false, false)
      ..hostname = '林晓的笔记本';
    incoming
      ..clear()
      ..addAll([mixed, files, control]);
    final both = find.byKey(const ValueKey('in-2'));
    final only = find.byKey(const ValueKey('in-1'));
    for (final (width, dark) in [
      (1090.0, false),
      (1090.0, true),
      (766.0, false),
      (386.0, true)
    ]) {
      await render(width, dark: dark);
      expect(map().incoming,
          [ConnectionLine.none, ConnectionLine.live, ConnectionLine.files]);
      expect(find.text('桌面 1 · 文件传输 2'), findsOneWidget);
      expect(find.text('桌面 1'), findsOneWidget);
      expect(find.text('林晓的笔记本'), findsOneWidget);
      expect(find.text('办公室电脑'), findsNWidgets(2));
      expect(find.text('设备 ID  1'), findsNothing);
      expect(tester.getSize(only).height, lessThan(56));
      expect(find.descendant(of: only, matching: find.text('IPv6 直连 · nearLink')), findsOneWidget);
      expect(tester.getSize(both).height,
          greaterThan(tester.getSize(outgoing).height));
      expect(
          tester
              .getCenter(find.descendant(of: both, matching: find.text('远程桌面')))
              .dy,
          lessThan(tester
              .getCenter(find.descendant(of: both, matching: find.text('文件传输')))
              .dy));
      final mode = dark ? 'dark' : 'light';
      await capture('mixed-$mode-${width.toInt()}');
    }
    await render(1090);
    await tester
        .tap(find.descendant(of: only, matching: find.byTooltip('文件传输详情')));
    await tester.pumpAndSettle();
    expect(find.text('传输进度'), findsOneWidget);
    expect(find.text('聊天'), findsOneWidget);
    expect(find.text('对方名称  测试用户'), findsOneWidget);
    expect(find.text('设备 ID  1'), findsOneWidget);
    await tester.tap(find.byTooltip('收起详情'));
    await tester.pumpAndSettle();
    expect(tester.getSize(only).height, lessThan(56));
    final jobs = fileModel.jobsFor(files.id);
    jobs.add(CmFileLog()
      ..state = JobState.inProgress
      ..fileName = 'demo.zip'
      ..totalSize = 100
      ..finishedSize = 42);
    await tester.pumpAndSettle();
    expect(find.text('42%'), findsOneWidget);
    expect(tester.getSize(only).height, lessThan(56));
    await render(766);
    expect(find.text('42%'), findsOneWidget);
    jobs.add(CmFileLog()..state = JobState.inProgress);
    await tester.pumpAndSettle();
    expect(find.text('2 项传输中'), findsOneWidget);
    expect(find.text('42%'), findsNothing);
    expect(tester.getSize(only).height, lessThan(56));
    jobs.clear();
    await tester.pumpAndSettle();
    expect(find.text('2 项传输中'), findsNothing);
    control.authorized = false;
    await render(1090);
    expect(map().incoming[1], ConnectionLine.files);
    expect(find.text('允许控制'), findsOneWidget);
    expect(find.text('当前无人通过远程桌面访问本机'), findsOneWidget);
    expect(find.text('文件传输 2 · 1 条待确认'), findsOneWidget);
    incoming.remove(control);
    await render(1090);
    expect(tester.getSize(both).height, lessThan(56));
    files.authorized = false;
    await render(1090);
    expect(map().incoming[2], ConnectionLine.waiting);
    expect(find.text('接受'), findsOneWidget);
    expect(find.text('设备 ID  1'), findsOneWidget);
    files.disconnected = true;
    await render(1090);
    expect(map().incoming[2], ConnectionLine.none);
    expect(find.text('移除记录'), findsOneWidget);

    model.removeWindow(1);
    files
      ..disconnected = false
      ..authorized = true;
    mixed.isFolderSync = true;
    final sync = Completer<void>();
    final running = model.trackFolderSync('round', '2', () => sync.future);
    model.update(2, {
      'peer': '1',
      'id': 'b',
      'kind': 'files',
      'phase': 'connected',
      'transfer': '接收 设计稿.zip',
      'progress': .68
    });
    Finder icon(ConnectionGlyph glyph) => find.byWidgetPredicate(
        (widget) => widget is ConnectionIcon && widget.glyph == glyph);
    for (final (width, dark) in [
      (1090.0, false),
      (1090.0, true),
      (766.0, true),
      (386.0, false)
    ]) {
      await render(width, dark: dark);
      expect(map().incoming,
          [ConnectionLine.none, ConnectionLine.sync, ConnectionLine.files]);
      expect(map().outgoing,
          [ConnectionLine.none, ConnectionLine.sync, ConnectionLine.files]);
      expect(find.text('文件传输 1 · 文件同步 1'), findsNWidgets(2));
      expect(find.descendant(of: both, matching: icon(ConnectionGlyph.sync)),
          findsOneWidget);
      expect(find.descendant(of: only, matching: icon(ConnectionGlyph.folder)),
          findsOneWidget);
      expect(find.byTooltip('文件同步详情'), findsOneWidget);
      expect(find.byTooltip('断开文件同步'), findsOneWidget);
      expect(tester.getSize(both).height, lessThan(56));
      final mode = dark ? 'dark' : 'light';
      await capture('sync-$mode-${width.toInt()}');
    }
    final send = Client(6, true, true, false, '', '2', false, false, false);
    incoming.add(send);
    model.update(
        3, {'peer': '2', 'id': 'a', 'kind': 'files', 'phase': 'connected'});
    for (final width in [1090.0, 766.0, 386.0]) {
      await render(width);
      expect(map().incoming[1], ConnectionLine.filesAndSync);
      expect(map().outgoing[1], ConnectionLine.filesAndSync);
      expect(both, findsOneWidget);
      expect(find.text('林晓的笔记本'), findsOneWidget);
      expect(find.text('开发主机'), findsOneWidget);
      expect(
          tester
              .getCenter(find.descendant(of: both, matching: find.text('文件传输')))
              .dy,
          lessThan(tester
              .getCenter(find.descendant(of: both, matching: find.text('文件同步')))
              .dy));
      expect(find.descendant(of: both, matching: icon(ConnectionGlyph.folder)),
          findsOneWidget);
      expect(find.descendant(of: both, matching: icon(ConnectionGlyph.sync)),
          findsOneWidget);
      await capture('parallel-${width.toInt()}');
    }
    incoming.add(control..authorized = true);
    await render(1090);
    expect(map().incoming[1], ConnectionLine.live);
    expect(find.text('桌面 1 · 文件传输 2 · 文件同步 1'), findsOneWidget);
    expect(find.descendant(of: both, matching: icon(ConnectionGlyph.sync)),
        findsOneWidget);
    sync.complete();
    await running;
    await tester.pump();
    expect(map().outgoing[1], ConnectionLine.files);
    model.removeWindow(3);
    await tester.pump();
    expect(map().outgoing, [ConnectionLine.none, ConnectionLine.files]);
  });
}
