import 'dart:async';
import 'dart:convert';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart' show kPeerMouseWheel;
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/widgets/remote_toolbar.dart';
import 'package:flutter_hbb/generated_bridge.dart' show RustdeskImpl;
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/native_model.dart';
import 'package:flutter_hbb/native/custom_cursor.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:image/image.dart' as img;
import 'package:vector_math/vector_math.dart' show Vector2;

class _Binding implements RustdeskImpl {
  final options = <String>[];
  final input = <(int, int, int)>[];
  Completer<String?>? read;
  Completer<void>? write;
  String view = kRemoteViewStyleCustom;
  String scroll = kRemoteScrollStyleAuto;

  @override
  dynamic noSuchMethod(Invocation call) {
    final args = call.namedArguments;
    switch (call.memberName) {
      case #translate:
        return args[#name];
      case #mainGetLocalOption:
      case #mainGetUserDefaultOption:
      case #getLocalFlutterOption:
        return '';
      case #isDisableAb:
      case #isDisableAccount:
      case #isDisableGroupPanel:
        return false;
      case #sessionGetScrollStyle:
        return Future<String?>.value(scroll);
      case #versionToNumber:
        return int.parse((args[#v] as String).replaceAll('.', ''));
      case #sessionGetViewStyle:
        return Future<String?>.value(view);
      case #sessionGetFlutterOption:
        return read?.future ?? Future<String?>.value('100');
      case #sessionSetFlutterOption:
        expectSync(args[#k], kCustomScalePercentKey);
        options.add(args[#v] as String);
        return write?.future ?? Future<void>.value();
      case #sessionSendMouseEvent:
        input.add((args[#mask] as int, args[#x] as int, args[#y] as int));
        return Future<void>.value();
      case #sessionSendMouse:
        expectSync(args[#msg], contains('relative_mouse_mode'));
        return Future<void>.value();
      case #sessionSetSize:
        return Future<void>.value();
    }
    throw StateError('Unexpected native call ${call.memberName}');
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Binding binding;
  late FFI session;
  late CanvasModel canvas;

  setUp(() {
    binding = _Binding();
    PlatformFFI.instance.setBindingForTesting(binding);
    session = FFI(null);
    canvas = session.canvasModel;
  });
  tearDown(() {
    if (binding.write?.isCompleted == false) binding.write!.complete();
    if (!session.closed) return session.close(closeSession: false);
  });

  Future<void> display(WidgetTester tester) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(800, 600);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.view.resetPhysicalSize);
    session.ffiModel.pi
      ..version = '1.5.0'
      ..displays.add(Display()
        ..width = 1600
        ..height = 1200);
    await session.ffiModel.updateCurDisplay(session.sessionId);
  }

  testWidgets('zoom updates before saving and closing preserves the last value',
      (tester) async {
    await display(tester);
    final updates = <int>[];
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: CustomScaleMenuControls(
                ffi: session, onChanged: updates.add))));
    await tester.pump();
    await tester.tap(find.byIcon(Icons.add));
    expect(canvas.scale, 1.01);
    await tester.sendEventToBinding(PointerScrollEvent(
        position: tester.getCenter(find.byType(Slider)),
        scrollDelta: const Offset(0, -120)));
    expect(canvas.scale, 1.06);
    expect(updates, [101, 106]);
    expect(binding.input, isEmpty);
    expect(binding.options, isEmpty);
    await tester.pumpWidget(const SizedBox.shrink());
    expect(binding.options, ['106']);
    await tester.pump(kDebounceCustomScaleDuration);
    expect(binding.options, ['106']);
  }, skip: !isWindows);

  testWidgets('in-flight reads and writes never replace the newest scale',
      (tester) async {
    await display(tester);
    binding.read = Completer<String?>();
    final stale = canvas.updateViewStyle();
    await tester.pump();
    binding.write = Completer<void>();
    canvas.previewCustomScale(180);
    binding.read!.complete('77');
    await stale;
    expect(canvas.scale, 1.80);
    await tester.pump(kDebounceCustomScaleDuration);
    expect(binding.options, ['180']);
    canvas.previewCustomScale(135);
    canvas.previewCustomScale(100);
    await tester.pump(kDebounceCustomScaleDuration);
    expect(binding.options, ['180']);
    binding.write!.complete();
    await tester.pump();
    expect(binding.options, ['180', '100']);
    expect(canvas.scale, 1.0);
    expect(binding.input, isEmpty);
    canvas.previewCustomScale(156);
    binding.view = kRemoteViewStyleAdaptive;
    await canvas.updateViewStyle(refreshMousePos: false);
    expect(canvas.viewStyle.style, kRemoteViewStyleAdaptive);
    await session.close(closeSession: false);
    expect(binding.options.last, '156');
  });

  testWidgets('DPI and resize preserve pending zoom without sending input',
      (tester) async {
    await display(tester);
    tester.view.devicePixelRatio = 2;
    canvas.previewCustomScale(125);
    expect(canvas.scale, 0.625);
    expect(canvas.imageOverflow.value, isTrue);
    session.ffiModel.setViewOnly('peer', true);
    tester.view.physicalSize = const Size(2560, 1600);
    await canvas.updateViewStyle();
    expect(canvas.scale, 0.625);
    expect(canvas.imageOverflow.value, isFalse);
    final origin = canvas.imageOffset;
    canvas.panViewOnly(const Offset(100, 100));
    expect(canvas.imageOffset, origin);
    expect(binding.input, isEmpty);
    await canvas.flushCustomScale();
    expect(binding.options, ['125']);
  });

  testWidgets('active control keeps the wheel and view-only pans locally',
      (tester) async {
    await display(tester);
    final input = session.inputModel;
    final initial = canvas.imageOffset;
    const wheel = PointerScrollEvent(scrollDelta: Offset(0, 32));
    input.onPointerSignalImage(wheel);
    expect(binding.input, [(kPeerMouseWheel, 0, -1)]);
    expect(canvas.imageOffset, initial);
    binding.input.clear();
    session.ffiModel.setViewOnly('peer', true);
    input.onPointerSignalImage(wheel);
    expect(canvas.imageOffset, initial - const Offset(0, 32));
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    input.onPointerSignalImage(wheel);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    expect(canvas.imageOffset, initial - const Offset(32, 32));
    input.onPointerPanZoomStart(const PointerPanZoomStartEvent());
    input.onPointerPanZoomUpdate(
        const PointerPanZoomUpdateEvent(panDelta: Offset(32, 32)));
    input.onPointerPanZoomEnd(const PointerPanZoomEndEvent());
    expect(canvas.imageOffset, initial);
    input.onPointerSignalImage(
        const PointerScrollEvent(scrollDelta: Offset(-15000, -15000)));
    expect(canvas.imageOffset, Offset.zero);
    input.onPointerSignalImage(
        const PointerScrollEvent(scrollDelta: Offset(15000, 15000)));
    expect(canvas.imageOffset,
        Offset(canvas.size.width - 1600, canvas.size.height - 1200));
    expect(binding.input, isEmpty);
  }, skip: !isWindows);

  testWidgets('auto-pan maps the current move against its new canvas offset',
      (tester) async {
    await display(tester);
    final pos = session.inputModel.handlePointerDevicePos('mouse',
        100 + CanvasModel.leftToEdge, 160 + CanvasModel.topToEdge, true, '');
    expect(pos!.x, 100 - canvas.x);
    expect(pos.y, 160 - canvas.y);
  });

  for (final mode in [kRemoteScrollStyleEdge, kRemoteScrollStyleBar]) {
    testWidgets('custom scale in $mode aligns overlay with scroll and input',
        (tester) async {
      await display(tester);
      binding.scroll = mode;
      await canvas.updateScrollStyle();
      await tester.pumpWidget(Directionality(
          textDirection: TextDirection.ltr,
          child: SingleChildScrollView(
            controller: canvas.scrollVertical,
            child: const SizedBox(height: 1200),
          )));
      canvas.performEdgeScroll(Vector2(50, 300));
      expect(canvas.scrollX, 0);
      expect(canvas.scrollY, 0.25);
      expect(canvas.imageOffset.dy, -300);
      final pos = session.inputModel.handlePointerDevicePos('mouse',
          100 + CanvasModel.leftToEdge, 160 + CanvasModel.topToEdge, true, '',
          moveCanvas: false);
      expect(pos!.y, 460);
      var moved = false;
      canvas.scrollPosition.addListener(() => moved = true);
      canvas.scrollVertical.jumpTo(120);
      expect(moved, isTrue);
      expect(canvas.imageOffset.dy, -120);
      canvas.previewCustomScale(125);
      expect(canvas.imageOffset.dy, -120);
      expect(canvas.scrollY, 120 / 1500);
      await canvas.flushCustomScale();
      await tester.pumpWidget(const SizedBox.shrink());
    });
  }

  testWidgets('a late shape is cached without repainting a newer cursor',
      (tester) async {
    final model = session.cursorModel;
    var paints = 0;
    model.addListener(() => ++paints);
    Map<String, dynamic> shape(String id) => {
          'id': id,
          'width': '16',
          'height': '16',
          'hotx': '1',
          'hoty': '3',
          'rgba': base64Encode(Uint8List(16 * 16 * 4)),
        };
    await tester.runAsync(() async {
      model.id = 'arrow';
      final lateShape = model.updateCursorData(shape('arrow'));
      model.id = 'beam';
      await model.updateCursorData(shape('beam'));
      await lateShape;
    });
    expect(model.cache?.id, 'beam');
    expect(paints, 1);
    model.updateCursorId({'id': 'beam'});
    expect(paints, 1);
    model.id = 'arrow';
    model.updateCursorId({'id': 'arrow'});
    expect(model.cache?.id, 'arrow');
    expect(paints, 2);
    await tester.runAsync(() async {
      final pending = model.updateCursorData(shape('arrow'));
      model.clear();
      await pending;
    });
    expect(model.cache, isNull);
    expect(paints, 2);
  });

  testWidgets('native cursor rebuilds avoid repeated activation and resizing',
      (tester) async {
    final model = session.cursorModel;
    final registrations = <String>[];
    final messenger = tester.binding.defaultBinaryMessenger;
    for (final channel in [
      SystemChannels.mouseCursor,
      const MethodChannel('flutter_custom_cursor')
    ]) {
      messenger.setMockMethodCallHandler(channel, (call) async {
        final name = call.arguments['name'] as String;
        if (call.method.startsWith('createCustomCursor')) {
          registrations.add(name);
        }
        return name;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    }
    final cache = CursorData(
        peerId: 'peer',
        id: 'arrow',
        image: img.Image(width: 24, height: 24),
        scale: 1,
        data: Uint8List(24 * 24 * 4),
        hotxOrigin: 3,
        hotyOrigin: 4,
        width: 24,
        height: 24);
    final first = buildCursorOfCache(model, 1, cache);
    for (var i = 0; i < 100; ++i) {
      expect(buildCursorOfCache(model, 1, cache), same(first));
    }
    buildCursorOfCache(model, 2, cache);
    final resized = cache.data;
    buildCursorOfCache(model, 1, cache);
    expect(cache.data, same(resized));
    expect(registrations.length, 2);
    model.clear();
    expect(model.activeNativeCursor, isNull);
    expect(buildCursorOfCache(model, 1, cache), isNot(same(first)));
    expect(registrations.length, 3);
    await session.close(closeSession: false);
  });
}
