import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/desktop/widgets/contact_agent_dialog.dart';

void main() {
  testWidgets('handoff preserves registration and the exact contact identity',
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
    const registration = '现有注册提示\nC:\\Program Files\\NearDesk\\NearDesk.exe';
    const name = '外场 "笔记本"\n一号';
    await tester.pumpWidget(MaterialApp(
        home: ContactAgentDialog(
            host: const WorkspaceHost(
                id: '521851960', name: name, hostname: 'DESKTOP-9950X'),
            load: () async => jsonEncode({'prompt': registration}))));
    await tester.tap(find.byKey(const ValueKey('copy-contact-agent')));
    await tester.pumpAndSettle();
    expect(copied, startsWith('$registration\n'));
    expect(copied, contains('neardesk_host_status 的 peer_id'));
    expect(copied, contains('fleet_hosts（probe=false）'));
    final target = copied!.split('\n').singleWhere((s) => s.startsWith('{'));
    expect(jsonDecode(target), {
      'peer_id': '521851960',
      'display_name': name,
      'hostname': 'DESKTOP-9950X',
    });
    expect(find.textContaining('已复制。'), findsOneWidget);
    expect(find.textContaining('已连接'), findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('unverified contact cannot prepare a control handoff',
      (tester) async {
    var loads = 0;
    await tester.pumpWidget(MaterialApp(
        home: ContactAgentDialog(
            host: const WorkspaceHost(
                id: 'unpaired', name: '外场电脑', requiresVerification: true),
            load: () async {
              loads++;
              return '{"prompt":"register"}';
            })));
    final button = find.byKey(const ValueKey('copy-contact-agent'));
    expect(tester.widget<FilledButton>(button).onPressed, isNull);
    await tester.tap(button);
    expect(loads, 0);
  });

  testWidgets('registration failures leave clipboard intact and allow retry',
      (tester) async {
    var ready = false, writes = 0;
    tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') writes++;
      return null;
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, null));
    await tester.pumpWidget(MaterialApp(
        home: ContactAgentDialog(
            host: const WorkspaceHost(id: 'pc', name: 'pc9950'),
            load: () async =>
                ready ? '{"prompt":"register"}' : '{"error":"配置文件不可读"}')));
    final button = find.byKey(const ValueKey('copy-contact-agent'));
    await tester.tap(button);
    await tester.pumpAndSettle();
    expect(writes, 0);
    expect(find.textContaining('配置文件不可读'), findsOneWidget);
    ready = true;
    await tester.tap(button);
    await tester.pumpAndSettle();
    expect(writes, 1);
    expect(find.textContaining('配置文件不可读'), findsNothing);
    expect(tester.takeException(), isNull);
  });
}
