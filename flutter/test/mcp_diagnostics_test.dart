import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/widgets/mcp_registration.dart';
import 'package:flutter_hbb/desktop/widgets/mcp_diagnostic_text.dart';

void main() {
  test('self-check names missing tools and changed targets require reload', () {
    expect(mcpDiagnosticText({'self_check': {'ok': false, 'missing_tools': ['fleet_upload_file']}}),
        contains('fleet_upload_file'));
    expect(mcpDiagnosticText({'configuration': 'reload_required'}), contains('重新加载 MCP'));
  });
  test('a paired contact is not proof of an agent connection or grant', () {
    final text = mcpDiagnosticText({
      'preflight': {
        'contact_pairing': 'verified',
        'configuration': 'configured',
        'agent_api': 'not_verified',
        'diagnostic': {'code': 'agent_endpoint_unavailable'}
      }
    });
    expect(text, contains('联系人：身份已验证'));
    expect(text, contains('Agent 接口：未验证'));
    expect(text, contains('授权项目：未验证'));
    expect(text, contains('无法打开 Agent 端点'));
  });
  test('no granted projects differs from grants not queried', () {
    final text = mcpDiagnosticText({
      'preflight': {
        'contact_pairing': 'verified',
        'configuration': 'configured',
        'agent_api': 'reachable',
        'data': {'projects': []}
      }
    });
    expect(text, contains('Agent 接口：已连通'));
    expect(text, contains('授权项目：无'));
  });
  testWidgets(
      'independent self-check cannot claim the current AI is registered',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: McpRegistrationCard(
                diagnose: () async => jsonEncode({
                      'configuration': 'valid',
                      'self_check': {'ok': true},
                      'current_ai_session': 'unknown'
                    })))));
    await tester.tap(find.byKey(const ValueKey('check-mcp-diagnostics')));
    await tester.pumpAndSettle();
    expect(find.textContaining('本机 MCP 接口自检：通过'), findsOneWidget);
    expect(
        find.textContaining('需在该会话调用 neardesk_mcp_status 确认'), findsOneWidget);
    expect(find.textContaining('注册成功'), findsNothing);
    expect(tester.takeException(), isNull);
  });
}
