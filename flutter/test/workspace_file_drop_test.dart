import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/desktop/pages/workspace_view.dart';
import 'package:flutter_hbb/desktop/pages/workspace_file_drop.dart';

Future<void> nativeEvent(
    WidgetTester tester, String method, Object arguments) async {
  final done = Completer<void>();
  tester.binding.defaultBinaryMessenger.handlePlatformMessage(
      'desktop_drop',
      const StandardMethodCodec()
          .encodeMethodCall(MethodCall(method, arguments)),
      (_) => done.complete());
  await done.future;
  await tester.pump();
}

void main() {
  testWidgets('Explorer file and folder drops target the chosen contact',
      (tester) async {
    tester.view.physicalSize = const Size(1440, 1000);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final drops = <String, List<String>>{};
    await tester.pumpWidget(MaterialApp(
        home: WorkspaceView(
            hosts: const [
          WorkspaceHost(id: 'one', name: 'pc9950'),
          WorkspaceHost(id: 'two', name: 'Field laptop')
        ],
            localId: 'local',
            localReady: true,
            onRefresh: () {},
            onSettings: () {},
            onLocalAccess: () {},
            onOpenReceived: () {},
            conversationBuilder: (host) => Text(host.name),
            syncPage: const SizedBox(),
            sessionsPage: const SizedBox(),
            onConnect: (_) {},
            onConversation: (_) {},
            onFavorite: (_) {},
            onDropFiles: (host, paths) => drops[host.id] = paths)));
    expect(find.byType(WorkspaceFileDrop), findsWidgets);
    final avatar = tester.getCenter(find.byKey(const ValueKey('avatar-two')));
    await nativeEvent(tester, 'entered', [avatar.dx, avatar.dy]);
    expect(find.text('松开发送到 Field laptop'), findsOneWidget);
    await nativeEvent(tester, 'performOperation',
        [r'C:\Users\Admin\Desktop\flight.bin', r'C:\Users\Admin\Desktop\Logs']);
    expect(drops.keys, ['two']);
    expect(drops['two'],
        [r'C:\Users\Admin\Desktop\flight.bin', r'C:\Users\Admin\Desktop\Logs']);
    expect(find.text('松开发送到 Field laptop'), findsNothing);
    final inspector =
        tester.getCenter(find.byKey(const ValueKey('avatar-one')).last);
    await nativeEvent(tester, 'entered', [inspector.dx, inspector.dy]);
    await nativeEvent(tester, 'performOperation', [r'C:\file.txt']);
    expect(drops['one'], [r'C:\file.txt']);
    await tester.tap(find.byKey(const ValueKey('nav-hosts')));
    await tester.pumpAndSettle();
    final compact = tester.getCenter(find.byKey(const ValueKey('avatar-two')));
    await nativeEvent(tester, 'entered', [compact.dx, compact.dy]);
    expect(tester.takeException(), isNull);
    await nativeEvent(tester, 'performOperation', [r'C:\compact.txt']);
    expect(drops['two'], [r'C:\compact.txt']);
    await tester.tap(find.byKey(const ValueKey('nav-hosts')));
    await tester.pumpAndSettle();
    expect(find.byType(WorkspaceFileDrop), findsWidgets);
    expect(tester.takeException(), isNull);
  });
  testWidgets('a modal dialog disables the underlying OS drop target',
      (tester) async {
    final drops = <List<String>>[];
    await tester.pumpWidget(MaterialApp(
        home: Builder(
            builder: (context) => Scaffold(
                body: WorkspaceFileDrop(
                    name: 'receiver',
                    onPaths: drops.add,
                    child: SizedBox(
                        width: 350,
                        height: 300,
                        child: TextButton(
                            onPressed: () => showDialog<void>(
                                context: context,
                                builder: (_) => const AlertDialog(
                                    content: Text('Settings'))),
                            child: const Text('Settings'))))))));
    final location = tester.getCenter(find.byType(WorkspaceFileDrop));
    await tester.tap(find.text('Settings'));
    await tester.pumpAndSettle();
    await nativeEvent(tester, 'entered', [location.dx, location.dy]);
    await nativeEvent(tester, 'performOperation', [r'C:\file.txt']);
    expect(drops, isEmpty);
    expect(tester.takeException(), isNull);
  });

  testWidgets('drop feedback reports queueing and actionable failures',
      (tester) async {
    tester.view.physicalSize = const Size(600, 400);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    var shouldFail = false;
    await tester.pumpWidget(MaterialApp(
        home: WorkspaceFileDrop(
            name: 'pc9950',
            onPaths: (paths) async {
              expect(paths, [r'C:\agent-sample.txt']);
              if (shouldFail) throw StateError('目标设备未准备好');
            },
            child: const SizedBox(width: 500, height: 300))));

    final location = tester.getCenter(find.byType(WorkspaceFileDrop));
    await nativeEvent(tester, 'entered', [location.dx, location.dy]);
    await nativeEvent(tester, 'performOperation', [r'C:\agent-sample.txt']);
    await tester.pump();
    expect(find.textContaining('已加入发送队列'), findsOneWidget);

    shouldFail = true;
    await nativeEvent(tester, 'entered', [location.dx, location.dy]);
    await nativeEvent(tester, 'performOperation', [r'C:\agent-sample.txt']);
    await tester.pump();
    expect(find.textContaining('发送失败'), findsOneWidget);
    expect(find.textContaining('目标设备未准备好'), findsOneWidget);
    expect(find.textContaining('发送文件'), findsOneWidget);
  });

  testWidgets('an unverified drop reports verification recovery',
      (tester) async {
    var verificationRequests = 0;
    await tester.pumpWidget(MaterialApp(
        home: WorkspaceFileDrop(
            name: 'pc9950',
            verificationRequired: true,
            onPaths: (_) => verificationRequests++,
            child: const SizedBox(width: 500, height: 300))));

    final location = tester.getCenter(find.byType(WorkspaceFileDrop));
    await nativeEvent(tester, 'entered', [location.dx, location.dy]);
    await nativeEvent(tester, 'performOperation', [r'C:\agent-sample.txt']);
    await tester.pump();
    expect(verificationRequests, 1);
    expect(find.textContaining('已请求验证'), findsOneWidget);
    expect(find.textContaining('验证后重试发送'), findsOneWidget);
  });
}
