import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/widgets/mcp_registration.dart';

void main() {
  testWidgets('registers the selected local client and reports the reload step', (tester) async {
    String? selected;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: McpRegistrationCard(
        register: (client) async { selected = client; }))));
    await tester.tap(find.byKey(const ValueKey('register-local-mcp')));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Codex'));
    await tester.pumpAndSettle();
    expect(selected, 'codex');
    expect(find.textContaining('重新打开该客户端'), findsOneWidget);
  });
  testWidgets('copies generated prompt exactly and only claims it was copied',
      (tester) async {
    String? copied;
    tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        copied = (call.arguments as Map)['text'] as String;
      }
      return null;
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, null));
    const prompt =
        '请注册到用户级配置\nC:\\Program Files\\NearDesk\\NearDesk.exe\n确认 tools/list';
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: McpRegistrationCard(
                load: () async => jsonEncode({'prompt': prompt})))));
    await tester.tap(find.byKey(const ValueKey('copy-mcp-registration')));
    await tester.pumpAndSettle();
    expect(copied, prompt);
    expect(find.textContaining('已复制。'), findsOneWidget);
    expect(find.textContaining('注册成功'), findsNothing);
    expect(tester.takeException(), isNull);
  });
  testWidgets('preparation and clipboard failures remain visible and retryable',
      (tester) async {
    var ready = false;
    tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        throw PlatformException(code: 'clipboard-unavailable');
      }
      return null;
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, null));
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: McpRegistrationCard(
                load: () async =>
                    ready ? '{"prompt":"register"}' : '{"error":"配置文件不可读"}'))));
    final button = find.byKey(const ValueKey('copy-mcp-registration'));
    await tester.tap(button);
    await tester.pumpAndSettle();
    expect(find.textContaining('配置文件不可读'), findsOneWidget);
    expect(find.textContaining('已复制。'), findsNothing);
    ready = true;
    await tester.tap(button);
    await tester.pumpAndSettle();
    expect(find.textContaining('clipboard-unavailable'), findsOneWidget);
    expect(tester.widget<FilledButton>(button).onPressed, isNotNull);
  });
}
