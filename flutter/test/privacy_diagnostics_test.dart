import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/privacy_settings.dart';
import 'package:flutter_hbb/desktop/widgets/session_diagnostics.dart';
import 'package:flutter_hbb/models/model.dart';

class _Quality extends ChangeNotifier implements QualityMonitorModel {
  @override
  final data = QualityMonitorData();
  @override
  String? get transport => null;
  @override
  dynamic noSuchMethod(Invocation call) => super.noSuchMethod(call);
}

void main() {
  testWidgets('privacy data and advanced settings follow the visible actions', (tester) async {
    final actions = <String>[];
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: PrivacySettings(
      advanced: const Text('自建信令服务'),
      query: (action) async {
        actions.add(action);
        return jsonEncode({'private': action == 'enable', 'records': action == 'clear' ? 0 : 3, 'journal': 0, 'units': 0});
      }))));
    await tester.pumpAndSettle();
    expect(find.text('自建信令服务'), findsNothing);
    await tester.tap(find.text('隐私模式'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('清除本机记录'));
    await tester.pumpAndSettle();
    expect(actions, ['summary', 'enable', 'clear']);
    await tester.tap(find.text('高级 / 专业模式'));
    await tester.pumpAndSettle();
    expect(find.text('自建信令服务'), findsOneWidget);
  });

  testWidgets('F12 is consumed once and the diagnostic panel absorbs pointer hits', (tester) async {
    final shortcut = DiagnosticsShortcut();
    int toggled = 0, remote = 0;
    const physical = PhysicalKeyboardKey.f12, logical = LogicalKeyboardKey.f12;
    for (final key in const <KeyEvent>[
      KeyDownEvent(physicalKey: physical, logicalKey: logical, timeStamp: Duration.zero),
      KeyUpEvent(physicalKey: physical, logicalKey: logical, timeStamp: Duration.zero),
    ]) {
      expect(shortcut.handle(key, () => toggled++), KeyEventResult.handled);
    }
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    const down = KeyDownEvent(physicalKey: physical, logicalKey: logical, timeStamp: Duration.zero);
    const up = KeyUpEvent(physicalKey: physical, logicalKey: logical, timeStamp: Duration.zero);
    expect(shortcut.handle(down, () => toggled++), KeyEventResult.ignored);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    expect(shortcut.handle(up, () => toggled++), KeyEventResult.ignored);
    expect(toggled, 1);
    final quality = _Quality();
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: Stack(children: [
      Positioned.fill(child: Listener(behavior: HitTestBehavior.opaque, onPointerDown: (_) => remote++)),
      SessionDiagnostics(model: quality, diagnose: () async => '本机检查已完成'),
    ]))));
    await tester.pumpAndSettle();
    await tester.tap(find.textContaining('本机检查已完成'));
    expect(remote, 0);
  });
}
