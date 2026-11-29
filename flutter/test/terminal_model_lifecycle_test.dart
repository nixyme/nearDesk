import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show LogicalKeyboardKey, SystemChannels;
import 'package:flutter_hbb/common.dart' show SessionID;
import 'package:flutter_hbb/generated_bridge.dart' show RustdeskImpl;
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/terminal_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:xterm/xterm.dart';

class _FakeFFI implements FFI {
  @override
  String id = 'test-peer';

  @override
  final sessionId = SessionID('00000000-0000-4000-8000-000000000001');

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _TerminalBindings extends Fake implements RustdeskImpl {
  final sent = <String>[];
  final firstSend = Completer<void>();
  Completer<void>? pendingOpen;
  int openCount = 0;
  int closeCount = 0;

  @override
  Future<void> sessionSendTerminalInput({
    required SessionID sessionId,
    required int terminalId,
    required String data,
    dynamic hint,
  }) async {
    sent.add(data);
    if (sent.length == 1) await firstSend.future;
  }

  @override
  Future<void> sessionOpenTerminal({
    required SessionID sessionId,
    required int terminalId,
    required int rows,
    required int cols,
    dynamic hint,
  }) async {
    openCount++;
    await pendingOpen?.future;
  }

  @override
  Future<void> sessionCloseTerminal({
    required SessionID sessionId,
    required int terminalId,
    dynamic hint,
  }) async {
    closeCount++;
  }
}

class _SlowTerminal extends TerminalModel {
  final transport = _TerminalBindings();

  @override
  RustdeskImpl get terminalBindings => transport;

  _SlowTerminal() : super(_FakeFFI());

  void opened({bool success = true}) => handleTerminalResponse({
        'type': 'opened',
        'terminal_id': terminalId,
        'success': success,
      });
}

void main() {
  testWidgets('live Enter waits for all keystrokes buffered before opening',
      (tester) async {
    final model = _SlowTerminal();
    addTearDown(model.dispose);
    await model.pasteText('git ');
    await model.sendVirtualKey('status');
    model.opened();
    await tester.pump();
    final enter = model.sendVirtualKey('\r');
    await tester.pump();
    expect(model.transport.sent, ['git ']);

    model.transport.firstSend.complete();
    await tester.pump();
    await enter;
    expect(model.transport.sent, ['git ', 'status', '\r']);
  });

  testWidgets('closing stops queued input while a native send is pending',
      (tester) async {
    final model = _SlowTerminal();
    addTearDown(model.dispose);
    model.opened();
    final first = model.sendVirtualKey('a');
    await tester.pump();
    final queued = model.pasteText('b');
    model.handleTerminalResponse({'type': 'closed', 'terminal_id': 0, 'exit_code': 0});
    await model.pasteText('typed after exit');
    model.transport.firstSend.complete();
    await tester.pump();
    await Future.wait([first, queued]);
    expect(model.transport.sent, ['a']);
    expect(model.debugBufferedInputCount, 0);
    expect(model.terminalOpened, isFalse);
  });

  testWidgets('reconnect drops unsent input from the previous shell',
      (tester) async {
    final model = _SlowTerminal();
    addTearDown(model.dispose);
    await model.openTerminal();
    model.opened();
    final first = model.sendVirtualKey('a');
    await tester.pump();
    final queued = model.pasteText('old paste');
    model.onReconnecting();
    model.opened(); // Late response before the next open request.
    await model.pasteText('during disconnect');
    await model.openTerminal();
    await model.pasteText('fresh paste');
    model.opened();
    final enter = model.sendVirtualKey('\r');
    model.transport.firstSend.complete();
    await tester.pump();
    await Future.wait([first, queued, enter]);
    expect(model.transport.sent, ['a', 'fresh paste', '\r']);
  });

  testWidgets('a tab created while connecting can retry open on peer ready',
      (tester) async {
    final model = _SlowTerminal();
    addTearDown(model.dispose);
    final earlyRequest = Completer<void>();
    model.transport.pendingOpen = earlyRequest;
    final early = model.openTerminal();
    await model.pasteText('pending');
    model.transport.pendingOpen = null;
    await model.openTerminal();
    earlyRequest.completeError(StateError('earlier connection unavailable'));
    await early;
    model.opened();
    model.transport.firstSend.complete();
    await tester.pump();
    expect(model.transport.openCount, 2);
    expect(model.transport.sent, ['pending']);
  });

  testWidgets('cancelling an issued open orders remote close after open',
      (tester) async {
    final model = _SlowTerminal();
    addTearDown(model.dispose);
    final transport = model.transport;
    transport.pendingOpen = Completer<void>();
    final opening = model.openTerminal();
    await model.pasteText('pending');
    final closing = model.closeTerminal();
    model.opened();
    await tester.pump();
    expect(transport.closeCount, 0);
    transport.pendingOpen!.complete();
    await tester.pump();
    await Future.wait([opening, closing]);
    expect(transport.closeCount, 1);
    expect(transport.sent, isEmpty);
    expect(model.terminalOpened, isFalse);
  });

  testWidgets('Enter waits for asynchronous bracketed clipboard paste',
      (tester) async {
    final model = _SlowTerminal();
    addTearDown(model.dispose);
    final clipboard = Completer<Map<String, String>>();
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform, (call) => clipboard.future);
    model.terminal.write('\x1b[?2004h');
    model.opened();
    final paste = model.pasteFromClipboard();
    final enter = model.sendVirtualKey('\r');
    await tester.pump();
    expect(model.transport.sent, isEmpty);
    clipboard.complete({'text': 'line 1\nline 2'});
    await tester.pump();
    model.transport.firstSend.complete();
    await tester.pump();
    expect(await paste, isTrue);
    await enter;
    expect(model.transport.sent, ['\x1b[200~line 1\nline 2\x1b[201~', '\r']);
  });

  testWidgets('platform paste shortcut uses the same terminal input queue',
      (tester) async {
    final model = _SlowTerminal();
    addTearDown(model.dispose);
    final clipboard = Completer<Map<String, String>>();
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform, (call) => clipboard.future);
    await tester.pumpWidget(MaterialApp(home: TerminalView(
      model.terminal,
      controller: model.terminalController,
      shortcuts: model.keyboardShortcuts,
      autofocus: true,
      hardwareKeyboardOnly: true,
    )));
    await tester.pump();
    model.opened();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyV);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    final enter = model.sendVirtualKey('\r');
    await tester.pump();
    expect(model.transport.sent, isEmpty);
    clipboard.complete({'text': 'clipboard'});
    model.transport.firstSend.complete();
    await tester.pump();
    await enter;
    expect(model.transport.sent, ['clipboard', '\r']);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('late clipboard read cannot block or paste into a new shell',
      (tester) async {
    final model = _SlowTerminal();
    addTearDown(model.dispose);
    final clipboard = Completer<Map<String, String>>();
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform, (call) => clipboard.future);
    model.opened();
    final paste = model.pasteFromClipboard();
    await tester.pump();
    model.onReconnecting();
    await model.openTerminal();
    model.opened();
    final fresh = model.sendVirtualKey('new');
    await tester.pump();
    expect(model.transport.sent, ['new']);
    model.transport.firstSend.complete();
    clipboard.complete({'text': 'old clipboard'});
    await tester.pump();
    expect(await paste, isFalse);
    await fresh;
    expect(model.transport.sent, ['new']);
  });

  testWidgets('failed or cancelled opening discards type-ahead and late input',
      (tester) async {
    for (final cancel in [false, true]) {
      final model = _SlowTerminal();
      addTearDown(model.dispose);
      await model.pasteText('pending');
      if (cancel) {
        await model.closeTerminal();
      } else {
        model.opened(success: false);
      }
      await model.pasteText('late');
      model.opened();
      await tester.pump();
      expect(model.transport.sent, isEmpty);
      expect(model.debugBufferedInputCount, 0);
      expect(model.terminalOpened, isFalse);
    }
  });

  test('ignores paste that completes after the terminal model is disposed',
      () async {
    final model = TerminalModel(_FakeFFI());
    final delayedClipboardText = Completer<String>();

    // This mirrors Ctrl/Cmd+V: clipboard access starts first, then the page and
    // model are disposed before the asynchronous read supplies its text.
    final paste = delayedClipboardText.future.then(model.pasteText);
    model.dispose();
    delayedClipboardText.complete('late clipboard text');
    await paste;

    expect(model.debugBufferedInputCount, 0);
  });

  test('ignores terminal text input after the terminal model is disposed', () {
    final model = TerminalModel(_FakeFFI());
    var checkedCtrlLock = false;
    var clearedCtrlLock = false;

    model.isCtrlLocked = () {
      checkedCtrlLock = true;
      return true;
    };
    model.clearCtrlLock = () {
      clearedCtrlLock = true;
    };

    model.dispose();
    model.terminal.textInput('d');

    expect(checkedCtrlLock, isFalse);
    expect(clearedCtrlLock, isFalse);
    expect(model.debugBufferedInputCount, 0);
  });

  testWidgets('UTF-8 survives split terminal packets and resets on close', (tester) async {
    final model = TerminalModel(_FakeFFI());
    addTearDown(model.dispose);
    model.terminal.resize(80, 24, 800, 480);
    await tester.pump();
    void data(dynamic chunk) => model.handleTerminalResponse({
          'type': 'data', 'terminal_id': 0, 'data': chunk,
        });

    for (final byte in utf8.encode('家和办公室 🏠')) {
      data(base64Encode([byte]));
    }
    data([0xe4]);
    data([0xb8, 0xad]);
    data([0xe4]);
    model.handleTerminalResponse({'type': 'closed', 'terminal_id': 0, 'exit_code': 0});
    expect(model.terminal.buffer.getText(), contains('家和办公室 🏠中�'));
    data('plain text!');
    expect(model.terminal.buffer.getText(), contains('plain text!'));
  });

  test('builds its terminal with the wheel button fix', () {
    final model = TerminalModel(_FakeFFI());
    addTearDown(model.dispose);

    final captured = <String>[];
    model.terminal.onOutput = captured.add;
    model.terminal.write('\x1b[?1000h\x1b[?1006h');
    model.terminal.mouseInput(
      TerminalMouseButton.wheelUp,
      TerminalMouseButtonState.down,
      const CellOffset(10, 5),
    );

    expect(captured.single, '\x1b[<64;11;6M');
  });
}
