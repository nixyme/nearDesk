import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/desktop_cursor_binding.dart';

class _RecordingMessenger extends BinaryMessenger {
  String? channel;
  ByteData? data;
  MessageHandler? handler;
  PlatformMessageResponseCallback? callback;
  Future<ByteData?>? response;

  @override
  Future<ByteData?>? send(String channel, ByteData? message) {
    this.channel = channel;
    data = message;
    return response;
  }

  @override
  void setMessageHandler(String channel, MessageHandler? handler) {
    this.channel = channel;
    this.handler = handler;
  }

  @override
  Future<void> handlePlatformMessage(String channel, ByteData? data,
      PlatformMessageResponseCallback? callback) async {
    this.channel = channel;
    this.data = data;
    this.callback = callback;
  }
}

class _CursorTestBinding extends AutomatedTestWidgetsFlutterBinding {
  late TestDefaultBinaryMessenger platformMessenger;

  @override
  TestDefaultBinaryMessenger createBinaryMessenger() {
    platformMessenger = super.createBinaryMessenger();
    return TestDefaultBinaryMessenger(
        DesktopCursorMessenger(platformMessenger));
  }
}

void main() {
  final binding = _CursorTestBinding();
  final channel = SystemChannels.mouseCursor;
  final codec = channel.codec;

  test('click uses an arrow and preserves device and platform response', () async {
    final platform = _RecordingMessenger();
    final messenger = DesktopCursorMessenger(platform);
    final message = codec.encodeMethodCall(const MethodCall(
        'activateSystemCursor', {'device': 12, 'kind': 'click', 'extra': true}));
    platform.response = Future.value(codec.encodeSuccessEnvelope(null));
    final response = messenger.send(channel.name, message);
    expect(response, same(platform.response));
    await response;
    final call = codec.decodeMethodCall(platform.data!);
    expect(platform.channel, channel.name);
    expect(call.method, 'activateSystemCursor');
    expect(call.arguments, {'device': 12, 'kind': 'basic', 'extra': true});
    expect(codec.decodeMethodCall(message).arguments['kind'], 'click');
  });

  test('other cursors and platform channels pass through unchanged', () {
    final platform = _RecordingMessenger();
    final messenger = DesktopCursorMessenger(platform);
    final messages = [
      for (final kind in [
        'basic', 'text', 'resizeLeftRight', 'resizeUpDown', 'none',
        'forbidden', 'wait', 'progress', 'futureCursor',
      ])
        codec.encodeMethodCall(MethodCall(
            'activateSystemCursor', {'device': 2, 'kind': kind})),
      codec.encodeMethodCall(const MethodCall('futureMethod', {'kind': 'click'})),
      ByteData(0),
      ByteData(1),
      null,
    ];
    for (final message in messages) {
      messenger.send(channel.name, message);
      expect(platform.data, same(message));
    }
    final data = codec.encodeMethodCall(
        const MethodCall('activateSystemCursor', {'kind': 'click'}));
    for (final name in [
      'flutter/textinput', 'flutter/platform', 'flutter/keyboard',
      'flutter_custom_cursor', 'neardesk/native',
    ]) {
      messenger.send(name, data);
      expect(platform.channel, name);
      expect(platform.data, same(data));
    }
  });

  test('incoming messages and handler registration keep original behavior',
      () async {
    final platform = _RecordingMessenger();
    final messenger = DesktopCursorMessenger(platform);
    Future<ByteData?> handler(ByteData? data) async => data;
    messenger.setMessageHandler('events', handler);
    expect(platform.channel, 'events');
    expect(platform.handler, same(handler));
    messenger.setMessageHandler('events', null);
    expect(platform.handler, isNull);
    final data = ByteData(4);
    void callback(ByteData? response) {}
    // ignore: deprecated_member_use
    await messenger.handlePlatformMessage('events', data, callback);
    expect(platform.channel, 'events');
    expect(platform.data, same(data));
    expect(platform.callback, same(callback));
  });

  for (final material3 in [false, true]) {
    testWidgets('Material ${material3 ? 3 : 2} controls keep arrow on hover',
        (tester) async {
      final cursors = <String>[];
      binding.platformMessenger.setMockMethodCallHandler(channel, (call) async {
        cursors.add(call.arguments['kind'] as String);
        return null;
      });
      addTearDown(() =>
          binding.platformMessenger.setMockMethodCallHandler(channel, null));
      await tester.pumpWidget(MaterialApp(
          theme: ThemeData(useMaterial3: material3),
          home: Scaffold(
              body: Column(children: [
            IconButton(
                key: const ValueKey('icon'),
                onPressed: () {},
                icon: const Icon(Icons.terminal)),
            InkWell(
                key: const ValueKey('contact'),
                onTap: () {},
                child: const SizedBox(width: 100, height: 40)),
            DropdownButton<String>(
                key: const ValueKey('dropdown'),
                value: 'one',
                items: const [DropdownMenuItem(value: 'one', child: Text('One'))],
                onChanged: (_) {}),
            PopupMenuButton<String>(
                key: const ValueKey('menu'),
                itemBuilder: (_) => const [
                      PopupMenuItem(value: 'files', child: Text('Files')),
                    ]),
            const TextField(key: ValueKey('text')),
            const MouseRegion(
                key: ValueKey('resize'),
                cursor: SystemMouseCursors.resizeLeftRight,
                child: SizedBox(width: 100, height: 40)),
          ]))));
      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await mouse.addPointer(location: const Offset(750, 550));
      addTearDown(mouse.removePointer);
      for (final key in ['icon', 'contact', 'dropdown', 'menu']) {
        await mouse.moveTo(tester.getCenter(find.byKey(ValueKey(key))));
        await tester.pump();
        expect(cursors.last, 'basic', reason: key);
      }
      await tester.tap(find.byKey(const ValueKey('menu')));
      await tester.pumpAndSettle();
      await mouse.moveTo(tester.getCenter(find.text('Files')));
      await tester.pump();
      expect(cursors.last, 'basic');
      await tester.tap(find.text('Files'));
      await tester.pumpAndSettle();
      await mouse.moveTo(const Offset(750, 550));
      Tooltip.dismissAllToolTips();
      await tester.pumpAndSettle(const Duration(milliseconds: 300));
      await tester.tap(find.byType(EditableText));
      await tester.pumpAndSettle();
      await mouse.moveTo(tester.getCenter(find.byType(EditableText)));
      await tester.pumpAndSettle();
      expect(cursors.last, 'text', reason: cursors.toString());
      await mouse.moveTo(tester.getCenter(find.byKey(const ValueKey('resize'))));
      await tester.pump();
      expect(cursors.last, 'resizeLeftRight');
      expect(cursors, isNot(contains('click')));
      expect(tester.takeException(), isNull);
    });
  }
}
