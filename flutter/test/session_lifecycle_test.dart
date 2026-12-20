import 'dart:async';
import 'dart:convert';

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/desktop/widgets/remote_toolbar.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/main.dart' show kWindowId;
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_hbb/models/input_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/native_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:image/image.dart' as img;

class _Binding implements RustdeskImpl {
  final mouse = <(int, int, int, bool, bool, bool, bool)>[];
  final modeMarkers = <Map<String, dynamic>>[];
  int toggles = 0;

  @override
  dynamic noSuchMethod(Invocation call) {
    switch (call.memberName) {
      case #translate:
        return call.namedArguments[#name];
      case #mainGetLocalOption:
      case #mainGetUserDefaultOption:
      case #getLocalFlutterOption:
        return '';
      case #isDisableAb:
      case #isDisableAccount:
      case #isDisableGroupPanel:
        return false;
      case #sessionSendMouse:
        final msg = jsonDecode(call.namedArguments[#msg] as String) as Map<String, dynamic>;
        if (!msg.containsKey('relative_mouse_mode')) {
          throw StateError('Ordinary mouse event used the JSON bridge');
        }
        modeMarkers.add(msg);
        return Future<void>.value();
      case #sessionSendMouseEvent:
        final args = call.namedArguments;
        mouse.add((args[#mask] as int, args[#x] as int, args[#y] as int,
            args[#alt] as bool, args[#ctrl] as bool, args[#shift] as bool, args[#command] as bool));
        return Future<void>.value();
      case #sessionToggleOption:
        toggles++;
        return Future<void>.value();
      case #sessionSendPointer:
        return Future<void>.value();
      case #mainClipCursor:
      case #mainSetCursorPosition:
        return true;
    }
    throw StateError('Unexpected native call ${call.memberName}');
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Binding binding;
  setUp(() {
    binding = _Binding();
    PlatformFFI.instance.setBindingForTesting(binding);
  });

  test('twenty transient sessions create no periodic polls', () async {
    var periodicTimers = 0;
    await runZoned(() async {
      for (var i = 0; i < 20; i++) {
        final session = FFI(null);
        await session.close(closeSession: false);
        await session.close(closeSession: false);
      }
    }, zoneSpecification: ZoneSpecification(
      createPeriodicTimer: (self, parent, zone, duration, callback) {
        periodicTimers++;
        return parent.createPeriodicTimer(zone, duration, callback);
      },
    ));
    expect(periodicTimers, 0);
  });

  testWidgets('non-square cursors and windows preserve both dimensions', (tester) async {
    final cursor = CursorData(peerId: 'peer', id: 'pointer',
        image: img.Image(width: 48, height: 12), data: null, scale: 1,
        width: 48, height: 12, hotxOrigin: 4, hotyOrigin: 3);
    cursor.updateGetKey(0.5);
    expect(cursor.scale, 1);
    const window = Rect.fromLTWH(0, 0, 1600, 800);
    expect(CursorModel.containsWindowPoint(window, 2, const Offset(700, 399)), isTrue);
    expect(CursorModel.containsWindowPoint(window, 2, const Offset(700, 401)), isFalse);

    final messenger = tester.binding.defaultBinaryMessenger;
    final deletes = <Object?>[];
    for (final channel in [SystemChannels.mouseCursor, const MethodChannel('flutter_custom_cursor')]) {
      messenger.setMockMethodCallHandler(channel, (call) async {
        deletes.add(call.arguments);
        return null;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    }
    final session = FFI(null);
    final model = session.cursorModel;
    model.updateDisplayOrigin(0, 0, updateCursorPos: false);
    model.addKey('test-cursor');
    model.clear();
    expect([model.x, model.y], [-10000, -10000]);
    expect(model.cachedKeys, isEmpty);
    await session.close(closeSession: false);
    expect(deletes, [{'name': 'test-cursor'}]);
  });

  test('modifier releases follow the key, including right Alt', () async {
    final session = FFI(null);
    final input = session.inputModel;
    const right = KeyDownEvent(physicalKey: PhysicalKeyboardKey.altRight,
        logicalKey: LogicalKeyboardKey.altRight, timeStamp: Duration.zero);
    input.handleKeyDownEventModifiers(right);
    expect(input.toReleaseKeys.lastRAltKeyEvent?.physicalKey, PhysicalKeyboardKey.altRight);
    expect(input.toReleaseKeys.lastLAltKeyEvent, isNull);
    final raw = ToReleaseRawKeys();
    const data = RawKeyEventDataWindows();
    raw.updateKeyDown(LogicalKeyboardKey.controlLeft, const RawKeyDownEvent(data: data));
    expect(raw.lastLCtrlKeyEvent, isNotNull);
    raw.updateKeyUp(LogicalKeyboardKey.controlLeft, const RawKeyUpEvent(data: data));
    expect(raw.lastLCtrlKeyEvent, isNull);
    await session.close(closeSession: false);
  });

  test('command stays active until all Meta and Super keys are up', () async {
    final session = FFI(null);
    final input = session.inputModel;
    final keys = [
      (LogicalKeyboardKey.metaLeft, PhysicalKeyboardKey.metaLeft),
      (LogicalKeyboardKey.metaRight, PhysicalKeyboardKey.metaRight),
      (LogicalKeyboardKey.superKey, PhysicalKeyboardKey.metaLeft),
    ];
    for (final (logical, physical) in keys) {
      input.handleKeyDownEventModifiers(KeyDownEvent(
          logicalKey: logical, physicalKey: physical, timeStamp: Duration.zero));
    }
    for (final (logical, physical) in keys) {
      input.handleKeyUpEventModifiers(KeyUpEvent(
          logicalKey: logical, physicalKey: physical, timeStamp: Duration.zero));
      expect(input.command, logical != LogicalKeyboardKey.superKey);
    }
    await session.close(closeSession: false);
  });

  test('fractional wheel input accumulates per axis', () async {
    final session = FFI(null);
    session.inputModel.shift = true;
    for (var i = 0; i < 4; i++) {
      session.inputModel.onPointerSignalImage(const PointerScrollEvent(scrollDelta: Offset(0, 0.25)));
      session.inputModel.onPointerSignalImage(const PointerScrollEvent(scrollDelta: Offset(-0.25, 0)));
    }
    expect(binding.mouse, [
      (3, 0, -1, false, false, false, false),
      (3, 1, 0, false, false, false, false),
    ]);
    await session.close(closeSession: false);
  });

  test('scroll and side button taps carry the held modifiers', () async {
    final session = FFI(null);
    final input = session.inputModel;
    input.ctrl = true;
    await input.scroll(-2);
    await input.tap(MouseButtons.back);
    expect(binding.mouse, [
      (3, 0, -2, false, true, false, false),
      (65, 0, 0, false, true, false, false),
      (66, 0, 0, false, true, false, false),
    ]);
    await session.close(closeSession: false);
    expect(binding.modeMarkers, [{'relative_mouse_mode': '0'}]);
  });

  testWidgets('desktop relative motion sends signed deltas and positionless buttons', (tester) async {
    final previousWindowId = kWindowId;
    kWindowId = 1;
    const channel = MethodChannel('mixin.one/flutter_multi_window');
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(channel, (call) async {
      expect(call.method, 'getFrame');
      return {'x': 0.0, 'y': 0.0, 'width': 1600.0, 'height': 900.0};
    });
    addTearDown(() {
      kWindowId = previousWindowId;
      messenger.setMockMethodCallHandler(channel, null);
    });
    final session = FFI(null);
    final input = session.inputModel;
    input.updateImageWidgetSize(const Size(800, 450));
    input.relativeMouseMode.value = true;
    input.alt = true;
    for (final p in [const Offset(350, 225), const Offset(353, 223), const Offset(356, 220)]) {
      input.onPointHoverImage(PointerHoverEvent(kind: PointerDeviceKind.mouse, position: p));
    }
    await tester.pump(const Duration(milliseconds: 17));
    input.onPointDownImage(const PointerDownEvent(kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton));
    input.onPointUpImage(const PointerUpEvent(kind: PointerDeviceKind.mouse));
    expect(binding.mouse, [
      (5, 6, -5, true, false, false, false),
      (17, 0, 0, true, false, false, false),
      (18, 0, 0, true, false, false, false),
    ]);
    await session.close(closeSession: false);
  });

  testWidgets('IME and right Shift keep Enter in the editor', (tester) async {
    const enter = KeyDownEvent(physicalKey: PhysicalKeyboardKey.enter,
        logicalKey: LogicalKeyboardKey.enter, timeStamp: Duration.zero);
    const editing = TextEditingValue(text: '你好', composing: TextRange(start: 0, end: 2));
    expect(isChatSendKey(enter, editing), isFalse);
    const committed = TextEditingValue(text: '你好');
    expect(isChatSendKey(enter, committed), isTrue);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftRight);
    expect(isChatSendKey(enter, committed), isFalse);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftRight);
  });

  test('changing ICE family drops old measurements and disconnect clears the route', () async {
    final session = FFI(null);
    final listener = session.ffiModel.startEventListener(session.sessionId, 'viewer');
    listener({'name': 'connection_ready', 'secure': 'true', 'direct': 'true', 'stream_type': 'WebRTC/IPv4'});
    listener({'name': 'update_quality_status', 'delay': '40'});
    final data = session.qualityMonitorModel.data;
    expect(data.path!.label, 'IPv4 直连 · WebRTC');
    expect(data.delay, '40');
    listener({'name': 'connection_path', 'stream_type': 'WebRTC/IPv6'});
    expect(data.path!.label, 'IPv6 直连 · WebRTC');
    expect(data.delay, isNull);
    listener({'name': 'connection_ended'});
    listener({'name': 'connection_path', 'stream_type': 'WebRTC/IPv4'});
    expect(data.path, isNull);
    expect(session.ffiModel.cachedPeerData.streamType, isEmpty);
    await session.close(closeSession: false);
  });

  testWidgets('native shortcuts reach the owning session listener', (tester) async {
    final session = FFI(null);
    final actions = <String>[];
    session.ffiModel.onSessionShortcut = actions.add;
    final listener = session.ffiModel.startEventListener(session.sessionId, 'viewer');
    for (final name in ['diagnostics', 'toolbar', 'fullscreen']) {
      listener({'name': 'session_shortcut', 'action': name});
    }
    session.ffiModel.onSessionShortcut = null;
    listener({'name': 'session_shortcut', 'action': 'diagnostics'});
    expect(actions, ['diagnostics', 'toolbar', 'fullscreen']);
    await session.close(closeSession: false);
  });

  testWidgets('the recovery shortcut restores a hidden toolbar once', (tester) async {
    final session = FFI(null);
    final state = ToolbarState()..hide.value = true;
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    const down = KeyDownEvent(physicalKey: PhysicalKeyboardKey.keyT, logicalKey: LogicalKeyboardKey.keyT,
        timeStamp: Duration.zero);
    const up = KeyUpEvent(physicalKey: PhysicalKeyboardKey.keyT, logicalKey: LogicalKeyboardKey.keyT,
        timeStamp: Duration.zero);
    expect(state.handleRecoveryKey(down, session.sessionId), KeyEventResult.handled);
    expect(state.hide.value, isFalse);
    expect(state.handleRecoveryKey(up, session.sessionId), KeyEventResult.handled);
    expect(binding.toggles, 1);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await session.close(closeSession: false);
  });

  testWidgets('stopping an active trackpad fling cancels pending input immediately',
      (tester) async {
    final session = FFI(null);
    final input = session.inputModel;
    input.onPointerPanZoomStart(const PointerPanZoomStartEvent());
    input.onPointerPanZoomUpdate(
        const PointerPanZoomUpdateEvent(panDelta: Offset(0, 30)));
    input.onPointerPanZoomEnd(const PointerPanZoomEndEvent());
    await tester.pump(const Duration(milliseconds: 35));
    final sent = binding.mouse.length;
    expect(sent, greaterThan(1));
    expect(binding.mouse.every((event) => event.$1 == 4 && event.$3 > 0), isTrue);
    final elapsed = Stopwatch()..start();
    input.waitLastFlingDone();
    elapsed.stop();
    expect(elapsed.elapsedMicroseconds, lessThan(2000));
    await tester.pump(const Duration(seconds: 1));
    expect(binding.mouse.length, sent);
    await session.close(closeSession: false);
  });
}
