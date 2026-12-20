import 'dart:async';
import 'dart:io';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/desktop/pages/conversation_page.dart';
import 'package:flutter_hbb/models/contact_workspace_bridge.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/contact_conversation_view.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/models/contact_model.dart';

void main() {
  for (final brightness in Brightness.values) {
    testWidgets('remote control icon contrast in ${brightness.name} mode',
        (tester) async {
      ContactWorkspaceBridge.handler = (_) async => {
            'host': {'id': 'peer', 'name': 'Desktop'},
            'thread': {'unread': 0, 'entries': []},
            'sync': {'loaded': true, 'pairs': [], 'statuses': {}},
          };
      addTearDown(() => ContactWorkspaceBridge.handler = null);
      await tester.pumpWidget(MaterialApp(
          theme: ThemeData(brightness: brightness),
          home: const ConversationPage(id: 'peer')));
      await tester.pump();
      final icon = find.descendant(
          of: find.byKey(const ValueKey('conversation-desktop')),
          matching: find.byIcon(Icons.desktop_windows_outlined));
      final context = tester.element(icon);
      final palette = DeskPalette.of(context);
      final foreground = IconTheme.of(context).color!;
      final background = palette.surface;
      expect(foreground, palette.text);
      final levels = [
        foreground.computeLuminance(),
        background.computeLuminance()
      ]..sort();
      expect((levels.last + 0.05) / (levels.first + 0.05),
          greaterThanOrEqualTo(4.5));
      await tester.pumpWidget(const SizedBox.shrink());
    });
  }

  test(
      'the OS notifies an open conversation when another writer publishes its receipt',
      () async {
    final dir = await Directory.systemTemp.createTemp('neardesk-receipt-');
    addTearDown(() => dir.delete(recursive: true));
    final file = File('${dir.path}/pc.conversation.jsonl');
    await file.writeAsString('receiving\n');
    final event = contactHistoryChanges(file.path)
        .first
        .timeout(const Duration(seconds: 3));
    await File('${dir.path}/other.conversation.jsonl')
        .writeAsString('unrelated');
    await file.writeAsString('received\n', mode: FileMode.append, flush: true);
    expect(await event, isA<FileSystemEvent>());
  });

  testWidgets(
      'a receipt during an outstanding snapshot repaints without a polling tick',
      (tester) async {
    tester.view.physicalSize = const Size(900, 760);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    Map<String, dynamic> view(String status) => {
          'host': {'id': 'peer', 'name': 'Desktop'},
          'thread': {
            'unread': 0,
            'entries': [
              {
                'id': 'attachment',
                'kind': 'file',
                'dir': 'in',
                'status': status,
                'items': ['test.bin']
              }
            ]
          },
          'sync': {'loaded': true, 'pairs': [], 'statuses': {}},
        };
    final stale = Completer<Map<String, dynamic>>();
    var requests = 0;
    ContactWorkspaceBridge.handler = (_) async {
      requests++;
      if (requests == 2) return await stale.future;
      return view(requests == 1 ? 'receiving' : 'received');
    };
    addTearDown(() => ContactWorkspaceBridge.handler = null);
    await tester
        .pumpWidget(const MaterialApp(home: ConversationPage(id: 'peer')));
    await tester.pump();
    expect(find.textContaining('接收中'), findsOneWidget);
    ContactWorkspaceBridge.notifyLocal('peer');
    ContactWorkspaceBridge.notifyLocal('other');
    ContactWorkspaceBridge.notifyLocal('peer');
    expect(requests, 2);
    stale.complete(view('receiving'));
    await tester.pump();
    await tester.pump();
    expect(requests, 3);
    expect(find.textContaining('已接收'), findsOneWidget);
    expect(find.textContaining('接收中'), findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets(
      'opening a conversation picks up a receipt written before the watcher was installed',
      (tester) async {
    tester.view.physicalSize = const Size(900, 760);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    var reads = 0;
    ContactWorkspaceBridge.handler = (_) async => {
          'host': {'id': 'peer', 'name': 'Desktop'},
          'thread': {
            'unread': 0,
            'history_file':
                '${Directory.systemTemp.path}/neardesk-open-receipt.jsonl',
            'entries': [
              {
                'id': 'attachment',
                'kind': 'file',
                'dir': 'in',
                'status': ++reads == 1 ? 'receiving' : 'received',
                'items': ['open.bin']
              }
            ]
          },
          'sync': {'loaded': true, 'pairs': [], 'statuses': {}},
        };
    addTearDown(() => ContactWorkspaceBridge.handler = null);
    await tester
        .pumpWidget(const MaterialApp(home: ConversationPage(id: 'peer')));
    await tester.pump();
    expect(reads, 2);
    expect(find.textContaining('已接收'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('file completion is visible while saving a read marker',
      (tester) async {
    final firstRead = Completer<void>();
    final acknowledged = <String>[];
    var status = 'receiving';
    ContactWorkspaceBridge.handler = (request) async {
      if (request['action'] == 'read') {
        acknowledged.add(request['versions']['file'] as String);
        if (acknowledged.length == 1) await firstRead.future;
        return {};
      }
      return {
        'host': {'id': 'peer', 'name': 'Desktop'},
        'thread': {
          'unread': 1,
          'versions': {'file': status},
          'entries': [
            {
              'id': 'file',
              'kind': 'file',
              'dir': 'in',
              'status': status,
              'items': ['receipt.bin']
            },
          ],
        },
        'sync': {'loaded': true, 'pairs': [], 'statuses': {}},
      };
    };
    addTearDown(() => ContactWorkspaceBridge.handler = null);
    await tester
        .pumpWidget(const MaterialApp(home: ConversationPage(id: 'peer')));
    await tester.pump();
    expect(acknowledged, ['receiving']);
    expect(find.textContaining('接收中'), findsOneWidget);

    status = 'received';
    ContactWorkspaceBridge.notifyLocal('peer');
    await tester.pump();
    expect(find.textContaining('已接收'), findsOneWidget);
    expect(find.textContaining('接收中'), findsNothing);
    expect(acknowledged, ['receiving']);

    firstRead.complete();
    await tester.pump();
    expect(acknowledged, ['receiving', 'received']);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets(
      'attachment bars use sent and written bytes and retire on receipt',
      (tester) async {
    tester.view.physicalSize = const Size(1000, 1000);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    var done = false, waitingForReceipt = false;
    ContactWorkspaceBridge.handler = (_) async => {
          'host': {'id': 'peer', 'name': 'Desktop'},
          'thread': {
            'unread': 0,
            'entries': [
              {
                'id': 'out',
                'kind': 'folder',
                'dir': 'out',
                'status': 'sending',
                'size': 0
              },
              {
                'id': 'in',
                'kind': 'file',
                'dir': 'in',
                'status': done ? 'received' : 'receiving',
                'size': 1024
              },
              {
                'id': 'empty',
                'kind': 'file',
                'dir': 'in',
                'status': done ? 'failed' : 'receiving',
                'size': 0
              },
            ],
            'receiving_finished': {'in': 512, 'empty': 0},
          },
          'transfer_bytes': {
            'out': {'finished': waitingForReceipt ? 2048 : 512, 'total': 2048}
          },
          'transfers': {'out': waitingForReceipt ? '等待对方完成接收' : '发送中'},
          'transfer_results': {if (done) 'out': 'sent'},
          'sync': {'loaded': true, 'pairs': [], 'statuses': {}},
        };
    addTearDown(() => ContactWorkspaceBridge.handler = null);
    await tester
        .pumpWidget(const MaterialApp(home: ConversationPage(id: 'peer')));
    await tester.pump();
    double? bar(String id) => tester
        .widget<LinearProgressIndicator>(find.descendant(
            of: find.byKey(ValueKey('entry-$id')),
            matching: find.byType(LinearProgressIndicator)))
        .value;
    expect(bar('out'), .25);
    expect(bar('in'), .5);
    expect(bar('empty'), isNull);
    expect(find.textContaining('512.00 B / 1.00 KB · 50%'), findsOneWidget);
    waitingForReceipt = true;
    ContactWorkspaceBridge.notifyLocal('peer');
    await tester.pump();
    expect(bar('out'), 1);
    expect(find.textContaining('等待对方完成接收'), findsOneWidget);
    expect(find.textContaining('已发送'), findsNothing);
    done = true;
    ContactWorkspaceBridge.notifyLocal('peer');
    await tester.pump();
    expect(find.byType(LinearProgressIndicator), findsNothing);
    expect(find.textContaining('已接收'), findsOneWidget);
    expect(find.textContaining('已发送'), findsOneWidget);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets(
      'a completed attachment is visible while more receipts are arriving',
      (tester) async {
    final snapshots = <Completer<Map<String, dynamic>>>[];
    ContactWorkspaceBridge.handler = (_) {
      final snapshot = Completer<Map<String, dynamic>>();
      snapshots.add(snapshot);
      return snapshot.future;
    };
    addTearDown(() => ContactWorkspaceBridge.handler = null);
    Map<String, dynamic> view(String first) => {
          'host': {'id': 'peer', 'name': 'Desktop'},
          'thread': {
            'unread': 0,
            'entries': [
              {
                'id': 'one',
                'kind': 'file',
                'dir': 'in',
                'status': first,
                'items': ['one.bin']
              },
              {
                'id': 'two',
                'kind': 'file',
                'dir': 'in',
                'status': 'receiving',
                'items': ['two.bin']
              },
            ]
          },
          'sync': {'loaded': true, 'pairs': [], 'statuses': {}},
        };
    await tester
        .pumpWidget(const MaterialApp(home: ConversationPage(id: 'peer')));
    snapshots.single.complete(view('receiving'));
    await tester.pump();
    expect(find.textContaining('接收中'), findsNWidgets(2));

    ContactWorkspaceBridge.notifyLocal('peer');
    // A second transfer publishes another change while the first one's result is being read.
    ContactWorkspaceBridge.notifyLocal('peer');
    snapshots[1].complete(view('received'));
    await tester.pump();
    expect(snapshots, hasLength(3));
    expect(find.textContaining('已接收'), findsOneWidget);
    expect(find.textContaining('接收中'), findsOneWidget);
    snapshots.last.complete(view('received'));
    await tester.pumpWidget(const SizedBox.shrink());
  });

  test(
      'the outgoing receipt completes a stale snapshot and preserves stored failures',
      () {
    final stale = {'dir': 'out', 'kind': 'file', 'status': 'sending'};
    expect(
        ContactMessage.fromJson(stale,
                transferStatus: '发送中', transferResult: 'sent')
            .statusLabel,
        '已发送');
    expect(
        ContactMessage.fromJson({...stale, 'status': 'failed'},
                transferResult: 'sent')
            .statusLabel,
        '失败');
  });

  test('attachment cards show a live rate only while transferring', () {
    for (final entry in [
      ('out', 'sending', '发送中 · 1.25 MB/s', 'sent', '已发送'),
      ('in', 'receiving', '接收中 · 256.00 KB/s', 'received', '已接收'),
    ]) {
      final record = {'kind': 'file', 'dir': entry.$1, 'status': entry.$2};
      expect(
          ContactMessage.fromJson(record, transferStatus: entry.$3).statusLabel,
          entry.$3);
      record['status'] = entry.$4;
      expect(
          ContactMessage.fromJson(record, transferStatus: entry.$3).statusLabel,
          entry.$5);
      if (entry.$1 == 'out') {
        expect(
            ContactMessage.fromJson(record, averageLabel: '平均 1.20 MB/s')
                .statusLabel,
            '已发送 · 平均 1.20 MB/s');
      }
    }
  });

  test('a text receipt says it reached the peer inbox', () {
    expect(
        ContactMessage.fromJson({
          'kind': 'text',
          'dir': 'out',
          'status': 'sent',
          'text': 'ACK-9950-ND-20261220'
        }).statusLabel,
        '已送达对方');
  });

  testWidgets(
      'conversation sends text, dispatches host actions and retains the draft on failure',
      (tester) async {
    tester.view.physicalSize = const Size(900, 760);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    var fail = false;
    final texts = <String>[], actions = <WorkspaceAction>[];
    await tester.pumpWidget(MaterialApp(
        home: ContactConversationView(
            host: const WorkspaceHost(id: 'pc', name: 'pc9950'),
            entries: const [
              ContactMessage(
                  id: 'a',
                  direction: 'in',
                  kind: 'text',
                  text: '设备已接好',
                  status: 'received',
                  timestamp: 1000),
              ContactMessage(
                  id: 'b',
                  direction: 'local',
                  kind: 'sync',
                  text: '记录文件被占用，将自动重试',
                  status: 'failed',
                  timestamp: 2000),
            ],
            onSend: (text) async {
              if (fail) throw StateError('offline');
              texts.add(text);
            },
            onAttachFiles: () {},
            onAttachFolder: () {},
            onOpenReceived: () {},
            onAccess: () {},
            onOpen: actions.add,
            onDrop: (_) {},
            onClose: () {},
            onMinimize: () {},
            onMaximize: () {},
            sharedBuilder: (_) => const Text('Shared directories for pc'),
            hardwareBuilder: (_) => const Text('Hardware for pc'),
            connectionBuilder: (_) => const Text('Connections for pc'),
            settingsBuilder: (_) => const Text('Peer settings'))));
    expect(find.byTooltip('打开远程桌面'), findsOneWidget);
    expect(find.text('发送文件夹'), findsNothing);
    expect(find.byTooltip('发送文件'), findsNWidgets(2));
    expect(find.text('设备已接好'), findsOneWidget);
    expect(find.textContaining('自动重试'), findsOneWidget);
    await tester.enterText(
        find.byKey(const ValueKey('conversation-composer')), '读取启动日志');
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('conversation-send')));
    await tester.pumpAndSettle();
    expect(texts, ['读取启动日志']);
    expect(
        tester
            .widget<TextField>(
                find.byKey(const ValueKey('conversation-composer')))
            .controller!
            .text,
        isEmpty);
    fail = true;
    await tester.enterText(
        find.byKey(const ValueKey('conversation-composer')), '保留草稿');
    await tester.pump();
    await tester.tap(find.byKey(const ValueKey('conversation-send')));
    await tester.pumpAndSettle();
    expect(
        tester
            .widget<TextField>(
                find.byKey(const ValueKey('conversation-composer')))
            .controller!
            .text,
        '保留草稿');
    await tester.tap(find.byKey(const ValueKey('conversation-desktop')));
    expect(actions, [WorkspaceAction.desktop]);
    expect(find.byTooltip('用本机 AI 操作'), findsOneWidget);
    await tester.tap(find.byKey(const ValueKey('conversation-agent')));
    await tester.pumpAndSettle();
    expect(find.text('本机 AI → pc9950'), findsOneWidget);
    expect(find.text('连接码：pc'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
        of: find.byKey(const ValueKey('conversation-send-file')),
        matching: find.byTooltip('更多发送方式')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('文件传输…'));
    await tester.pumpAndSettle();
    expect(find.text('Shared directories for pc'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
        of: find.byKey(const ValueKey('conversation-terminal')),
        matching: find.byTooltip('更多终端方式')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('硬件与调试…'));
    await tester.pumpAndSettle();
    expect(find.text('Hardware for pc'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
        of: find.byKey(const ValueKey('conversation-options')),
        matching: find.byTooltip('更多电脑选项')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('连接详情与登录偏好'));
    await tester.pumpAndSettle();
    expect(find.text('Connections for pc'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('conversation-options')));
    await tester.pumpAndSettle();
    expect(find.text('Peer settings'), findsOneWidget);
    await tester.tap(find.text('关闭'));
    await tester.pumpAndSettle();
    expect(
        tester
            .widget<TextField>(
                find.byKey(const ValueKey('conversation-composer')))
            .controller!
            .text,
        '保留草稿');
    expect(tester.takeException(), isNull);
  });

  testWidgets('received attachment exposes its entry-specific folder action',
      (tester) async {
    String? opened;
    await tester.pumpWidget(MaterialApp(
        home: ContactConversationView(
            host: const WorkspaceHost(id: 'pc9950', name: 'pc9950'),
            entries: const [
              ContactMessage(
                  id: 'receipt-1',
                  direction: 'in',
                  kind: 'file',
                  text: 'agent-sample.txt',
                  status: 'received',
                  timestamp: 1000),
            ],
            onSend: (_) async {},
            onAttachFiles: () {},
            onAttachFolder: () {},
            onOpenReceived: () {},
            onOpenAttachmentFolder: (id) async => opened = id,
            onAccess: () {},
            onOpen: (_) {},
            onDrop: (_) {},
            onClose: () {},
            onMinimize: () {},
            onMaximize: () {},
            sharedBuilder: (_) => const SizedBox.shrink(),
            hardwareBuilder: (_) => const SizedBox.shrink(),
            connectionBuilder: (_) => const SizedBox.shrink(),
            settingsBuilder: (_) => const SizedBox.shrink())));
    await tester.pump();

    final button =
        find.byKey(const ValueKey('open-attachment-folder-receipt-1'));
    expect(button, findsOneWidget);
    await tester.tap(button);
    await tester.pump();
    expect(opened, 'receipt-1');
  });

  testWidgets(
      'received attachment opens its folder from single and double click',
      (tester) async {
    var opened = <String>[];
    await tester.pumpWidget(MaterialApp(
        home: ContactConversationView(
            host: const WorkspaceHost(id: 'pc9950', name: 'pc9950'),
            entries: const [
              ContactMessage(
                  id: 'receipt-click',
                  direction: 'in',
                  kind: 'file',
                  text: 'agent-sample.txt',
                  status: 'received',
                  timestamp: 1000),
            ],
            onSend: (_) async {},
            onAttachFiles: () {},
            onAttachFolder: () {},
            onOpenReceived: () {},
            onOpenAttachmentFolder: (id) async => opened.add(id),
            onAccess: () {},
            onOpen: (_) {},
            onDrop: (_) {},
            onClose: () {},
            onMinimize: () {},
            onMaximize: () {},
            sharedBuilder: (_) => const SizedBox.shrink(),
            hardwareBuilder: (_) => const SizedBox.shrink(),
            connectionBuilder: (_) => const SizedBox.shrink(),
            settingsBuilder: (_) => const SizedBox.shrink())));
    await tester.pump();

    final card =
        find.byKey(const ValueKey('received-attachment-receipt-click'));
    expect(card, findsOneWidget);
    await tester.tap(card);
    await tester.pump(const Duration(milliseconds: 400));
    expect(opened, ['receipt-click']);

    opened.clear();
    await tester.tap(card);
    await tester.pump(const Duration(milliseconds: 100));
    await tester.tap(card);
    await tester.pumpAndSettle();
    expect(opened, ['receipt-click']);
  });
}
