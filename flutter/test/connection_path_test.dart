import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/desktop/pages/workspace_sessions.dart';
import 'package:flutter_hbb/desktop/widgets/ipv6_advice.dart';
import 'package:flutter_hbb/desktop/widgets/session_diagnostics.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/connection_path.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/native_model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_hbb/models/workspace_connections.dart';
import 'package:flutter_test/flutter_test.dart';

class _Network extends Fake implements RustdeskImpl {
  bool enabled = true, fixed = false, hidden = false;
  int checks = 0;
  Map<String, dynamic> report = {
    'blockers': ['adapter_binding_disabled'],
    'has_public_ipv6': false,
  };
  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      enabled ? 'Y' : 'N';
  @override
  bool mainIsOptionFixed({required String key, dynamic hint}) => fixed;
  @override
  String mainGetBuildinOption({required String key, dynamic hint}) =>
      hidden ? 'Y' : '';
  @override
  bool isIncomingOnly({dynamic hint}) => false;
  @override
  Future<String> mainGetCommon({required String key, dynamic hint}) async {
    expect(key, 'connection-diagnosis');
    checks++;
    return jsonEncode(report);
  }
}

class _Parent extends Fake implements FFI {}

void main() {
  test('both ends identify encrypted forwarding even with a legacy direct hint', () {
    for (final direct in [true, false]) {
      final route = ConnectionPath('PeerRelay', direct: direct);
      expect(route.label, '设备中继 · 端到端加密');
      expect(route.family, isNull);
    }
  });
  late _Network network;
  setUp(() {
    network = _Network();
    PlatformFFI.instance.setBindingForTesting(network);
  });

  test('only displays the transport and family actually reported', () {
    expect(const ConnectionPath('Nearlink/IPv6', direct: true).label,
        'IPv6 直连 · nearLink');
    expect(
        const ConnectionPath('UDP/IPv4', direct: true).label, 'IPv4 直连 · UDP');
    expect(const ConnectionPath('WebRTC/IPv6', direct: false).label,
        'IPv6 TURN 中继 · WebRTC');
    expect(const ConnectionPath('TCP', direct: true).label, '直连 · TCP');
    expect(const ConnectionPath('IPv6', direct: true).label, 'IPv6 直连');
    expect(const ConnectionPath('Nearlink', direct: true).family, isNull);
  });

  test('each tab sends its own path and clears it on retry', () {
    final connections = WorkspaceConnections();
    final reporter = SessionReporter('tab', 'office', SessionKind.desktop,
        send: (data) async => connections.update(1, data));
    addTearDown(reporter.close);
    reporter.phase(SessionPhase.connected,
        direct: true, streamType: 'TCP/IPv4');
    reporter.latency('190');
    reporter
        .latency('190', suggestIpv6: true, comparison: (ipv4: 190, ipv6: 51));
    expect(connections.sessions.single.suggestIpv6, isTrue);
    expect(connections.sessions.single.comparison, (ipv4: 190, ipv6: 51));
    reporter.phase(SessionPhase.retrying);
    reporter.ended();
    expect(connections.sessions.single.phase, SessionPhase.retrying);
    expect(connections.sessions.single.path, isNull);
    expect(connections.sessions.single.delay, isNull);
    expect(connections.sessions.single.suggestIpv6, isFalse);
    expect(connections.sessions.single.comparison, isNull);
    reporter.phase(SessionPhase.connected,
        direct: true, streamType: 'UDP/IPv6');
    expect(connections.sessions.single.path!.label, 'IPv6 直连 · UDP');
    reporter.pathChanged('WebRTC/IPv4');
    expect(connections.sessions.single.path!.label, 'IPv4 直连 · WebRTC');
    reporter.ended();
    expect(connections.sessions.single.phase, SessionPhase.interrupted);
    expect(connections.sessions.single.path, isNull);
  });

  test('compare medians and suppress suggestions if IPv6 was not better', () {
    final q = Ipv4Quality();
    q.update(recentIpv6: '80');
    for (final ms in ['200', '99', '90']) {
      q.update(delay: ms);
    }
    expect(q.comparison, isNull);
    q.update(delay: '100');
    q.update(delay: '103');
    expect(q.comparison, (ipv4: 100, ipv6: 80));
    q.update(recentIpv6: '202');
    for (var i = 0; i < 3; ++i) {
      q.update(delay: '195', loss: '5');
    }
    expect(q.suggestIpv6, isFalse);
    q.update(recentIpv6: '');
    expect(q.suggestIpv6, isTrue);
    q.update(delay: '60', loss: '0');
    expect(q.suggestIpv6, isFalse);
    q.update(recentIpv6: '46');
    q.update(delay: '60');
    expect(q.comparison, isNull);
    q.update(recentIpv6: '45');
    expect(q.comparison, (ipv4: 60, ipv6: 45));
  });

  test('only sustained loss on distinct reports counts', () {
    final q = Ipv4Quality();
    for (final loss in ['5', '', '4.9', '5', '6', '']) {
      q.update(loss: loss);
    }
    expect(q.suggestIpv6, isFalse);
    q.update(loss: '5');
    expect(q.suggestIpv6, isTrue);
    q.update(loss: '1');
    expect(q.suggestIpv6, isFalse);
  });

  testWidgets('supports mixed paths, incoming snapshots and a narrow overview',
      (tester) async {
    final connections = WorkspaceConnections();
    for (final kind in ['desktop', 'files']) {
      connections.update(1, {
        'id': kind,
        'kind': kind,
        'peer': '111',
        'phase': 'connected',
        'direct': true,
        'streamType': kind == 'files' ? 'TCP/IPv4' : 'UDP/IPv6',
      });
    }
    final peer = Client(2, true, true, false, '', '222', false, false, false)
      ..streamType = 'Nearlink/IPv4';
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(360, 820);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.view.resetPhysicalSize);
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: WorkspaceSessions(
                clients: [Client.fromJson(peer.toJson())],
                hosts: const [],
                connections: connections))));
    expect(find.text('IPv4 直连 · TCP'), findsOneWidget);
    expect(find.text('IPv6 直连 · UDP'), findsOneWidget);
    expect(find.text('IPv4 直连 · nearLink'), findsOneWidget);
    expect(tester.takeException(), isNull);
    expect(network.checks, 0);
  });

  testWidgets(
      'the overlay only checks sustained IPv4 trouble and opens Windows instructions locally',
      (tester) async {
    final quality = QualityMonitorModel(WeakReference(_Parent()));
    addTearDown(quality.dispose);
    quality.resetConnectionMetrics(
        path: const ConnectionPath('TCP/IPv4', direct: true));
    var remoteClicks = 0;
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: Stack(children: [
      Positioned.fill(
          child: Listener(
              behavior: HitTestBehavior.opaque,
              onPointerDown: (_) => remoteClicks++)),
      Positioned(
          left: 6,
          right: 6,
          bottom: 6,
          child: Align(
              alignment: Alignment.centerRight,
              child: SessionStatusLine(model: quality))),
    ]))));
    await tester.tap(find.text('IPv4 直连 · TCP'), warnIfMissed: false);
    expect(remoteClicks, 1);
    for (final delay in ['151', '156', '150', '190', '201']) {
      quality.updateQualityStatus({'delay': delay});
      quality.updateQualityStatus({'speed': '260kB/s', 'delay': ''});
    }
    await tester.pumpAndSettle();
    expect(network.checks, 0);
    quality.updateQualityStatus({'delay': '180'});
    await tester.pumpAndSettle();
    expect(network.checks, 1);
    expect(find.textContaining('IPv4 直连 · TCP · 180 ms'), findsOneWidget);
    await tester.tap(find.text('检查 IPv6 设置'));
    await tester.pumpAndSettle();
    expect(find.textContaining('ncpa.cpl'), findsOneWidget);
    expect(find.textContaining('TCP/IPv6'), findsOneWidget);
    await tester.tap(find.text('知道了'));
    await tester.pumpAndSettle();
    await tester.tap(find.byTooltip('关闭建议'));
    await tester.pumpAndSettle();
    expect(remoteClicks, 1);
    expect(find.text('检查 IPv6 设置'), findsNothing);
    quality.updateQualityStatus({'delay': '30'});
    await tester.pumpAndSettle();
    for (var i = 0; i < 3; i++) {
      quality.updateQualityStatus({'delay': '190'});
    }
    await tester.pumpAndSettle();
    expect(find.text('检查 IPv6 设置'), findsNothing);
    quality.resetConnectionMetrics(
        path: const ConnectionPath('UDP/IPv6', direct: true));
    for (var i = 0; i < 4; i++) {
      quality.updateQualityStatus({'receive_loss': '10'});
    }
    await tester.pumpAndSettle();
    expect(find.text('IPv6 直连 · UDP'), findsOneWidget);
    expect(network.checks, 1);
    quality.resetConnectionMetrics();
    await tester.pump();
    expect(find.textContaining('直连'), findsNothing);
  }, skip: !Platform.isWindows);

  testWidgets(
      'shows recent RTTs for the same peer and drops the prompt after recovery',
      (tester) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(340, 430);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.view.resetPhysicalSize);
    network.enabled = false;
    final quality = QualityMonitorModel(WeakReference(_Parent()));
    addTearDown(quality.dispose);
    quality.resetConnectionMetrics(
        path: const ConnectionPath('TCP/IPv4', direct: true));
    await tester.pumpWidget(
        MaterialApp(home: Scaffold(body: SessionStatusLine(model: quality))));
    quality.updateQualityStatus({'speed': '260kB/s', 'recent_ipv6_ms': '42'});
    for (final ms in ['0', '80', '95']) {
      quality.updateQualityStatus(
          {'delay': ms, 'speed': '', 'recent_ipv6_ms': ''});
    }
    await tester.pumpAndSettle();
    expect(find.textContaining('近期 IPv6'), findsNothing);
    quality.updateQualityStatus({'delay': '90'});
    await tester.pumpAndSettle();
    await tester.tap(find.text('近期 IPv6 延迟更低 · 尝试开启 IPv6'));
    await tester.pumpAndSettle();
    expect(find.textContaining('IPv6 约 42 ms，当前 IPv4 约 90 ms'), findsOneWidget);
    expect(tester.takeException(), isNull);
    await tester.tap(find.text('知道了'));
    await tester.pumpAndSettle();
    quality.updateQualityStatus({'delay': '42'});
    quality.updateQualityStatus({'delay': '40'});
    await tester.pumpAndSettle();
    expect(find.textContaining('近期 IPv6'), findsNothing);
    expect(network.checks, 0);
  });

  testWidgets(
      'F12 and the overview show the same path and the measured comparison',
      (tester) async {
    network.enabled = false;
    final connections = WorkspaceConnections();
    final quality = QualityMonitorModel(WeakReference(_Parent()));
    addTearDown(quality.dispose);
    const path = ConnectionPath('Nearlink/IPv4', direct: true);
    quality.resetConnectionMetrics(path: path);
    quality.updateQualityStatus({'speed': '100kB/s', 'recent_ipv6_ms': '30'});
    for (final ms in ['80', '81', '79']) {
      quality.updateQualityStatus({'delay': ms});
    }
    final reporter = SessionReporter('viewer', 'office', SessionKind.desktop,
        send: (data) async => connections.update(1, data));
    addTearDown(reporter.close);
    reporter.phase(SessionPhase.connected, direct: true, streamType: path.streamType);
    reporter.latency(quality.data.delay,
        suggestIpv6: quality.data.ipv4.suggestIpv6,
        comparison: quality.data.ipv4.comparison);
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: WorkspaceSessions(
        clients: const [], hosts: const [], connections: connections))));
    await tester.pumpAndSettle();
    expect(find.text(path.label), findsOneWidget);
    await tester.tap(find.textContaining('近期 IPv6 延迟更低'));
    await tester.pumpAndSettle();
    expect(find.textContaining('IPv6 约 30 ms，当前 IPv4 约 80 ms'), findsOneWidget);
    await tester.tap(find.text('知道了'));
    await tester.pumpAndSettle();
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SessionDiagnostics(
        model: quality, diagnose: () async => '检查完成'))));
    await tester.pumpAndSettle();
    expect(find.text(path.label), findsOneWidget);
    expect(find.text('30 ms'), findsOneWidget);
    expect(find.text('79 ms'), findsOneWidget);
  });

  testWidgets(
      'nearDesk switch off shows the right steps and policy lock suppresses advice',
      (tester) async {
    network.enabled = false;
    await tester
        .pumpWidget(const MaterialApp(home: Scaffold(body: Ipv6Advice())));
    await tester.pumpAndSettle();
    await tester.tap(find.text('尝试开启 IPv6'));
    await tester.pumpAndSettle();
    expect(find.textContaining('启用 IPv6 P2P 连接'), findsOneWidget);
    expect(find.textContaining('显示专业设置'), findsOneWidget);
    expect(find.textContaining('ncpa.cpl'), findsNothing);
    await tester.tap(find.text('路由器'));
    await tester.pumpAndSettle();
    expect(find.textContaining('管理地址'), findsOneWidget);
    expect(find.textContaining('保留 IPv4'), findsOneWidget);
    expect(find.textContaining('上网设置'), findsOneWidget);
    expect(find.textContaining('点「保存」'), findsOneWidget);
    await tester.tap(find.text('电脑设置'));
    await tester.pumpAndSettle();
    expect(find.textContaining('管理地址'), findsNothing);
    expect(find.textContaining('先结束远控'), findsOneWidget);
    if (Platform.isWindows) {
      expect(find.textContaining('ncpa.cpl'), findsOneWidget);
    }
    await tester.tap(find.text('nearDesk'));
    await tester.pumpAndSettle();
    expect(find.textContaining('启用 IPv6 P2P 连接'), findsOneWidget);
    network.fixed = true;
    expect(await Ipv6Guide.check(), isNull);
    network.fixed = false;
    network.hidden = true;
    expect(await Ipv6Guide.check(), isNull);
    expect(network.checks, 0);
  });

  testWidgets('no public IPv6 address opens the router guide on a small screen',
      (tester) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(340, 430);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.view.resetPhysicalSize);
    network.report['blockers'] = ['no_usable_address'];
    await localDiagnosis();
    await tester
        .pumpWidget(const MaterialApp(home: Scaffold(body: Ipv6Advice())));
    await tester.pumpAndSettle();
    await tester.tap(find.text('查看路由器 IPv6 设置'));
    await tester.pumpAndSettle();
    expect(find.textContaining('管理地址'), findsOneWidget);
    expect(find.textContaining('先结束远控'), findsOneWidget);
    expect(find.text('复制内容').hitTestable(), findsOneWidget);
    await tester.ensureVisible(find.textContaining('宽带运营商'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('电脑设置'));
    await tester.pumpAndSettle();
    expect(find.textContaining('ncpa.cpl'), findsOneWidget);
    await tester.tap(find.text('知道了'));
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsNothing);
    expect(network.checks, 1);
  }, skip: !Platform.isWindows);

  testWidgets('copy includes each available page once, current page first',
      (tester) async {
    final copies = <String>[];
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        copies.add(call.arguments['text'] as String);
      }
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(SystemChannels.platform, null));
    await tester.pumpWidget(const MaterialApp(home: Scaffold()));
    showIpv6Guide(tester.element(find.byType(Scaffold)),
        suggestion: Ipv6Guide.network, comparison: (ipv4: 95, ipv6: 37));
    await tester.pumpAndSettle();
    expect(copies, isEmpty);
    for (final topic in [Ipv6Guide.network, Ipv6Guide.adapter, Ipv6Guide.app]) {
      await tester.tap(find.text(topic.label));
      await tester.pumpAndSettle();
      await tester.tap(find.text('复制内容'));
      await tester.pumpAndSettle();
      expect(find.text('已复制'), findsOneWidget);
      final text = copies.last;
      expect(text.split('\n')[3], startsWith(topic.label));
      for (final guide in Ipv6Guide.values) {
        for (final step in guide.steps) {
          expect(step.allMatches(text), hasLength(1));
        }
      }
      expect(text, contains('先结束远控'));
      expect(text, contains('IPv6 直连'));
      expect(text, isNot(contains('AI')));
      expect(text, isNot(contains(' ms')));
    }
    expect(copies, hasLength(3));
  });

  testWidgets('manual help works offline and respects a locked nearDesk option',
      (tester) async {
    network.fixed = true;
    String? copied;
    var fail = true;
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        if (fail) throw PlatformException(code: 'unavailable');
        copied = call.arguments['text'] as String;
      }
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(SystemChannels.platform, null));
    await tester.pumpWidget(const MaterialApp(home: Scaffold()));
    showIpv6Guide(tester.element(find.byType(Scaffold)));
    await tester.pumpAndSettle();
    expect(find.text('如何开启 IPv6'), findsOneWidget);
    expect(find.textContaining('延迟或丢包偏高'), findsNothing);
    expect(find.textContaining('部分网卡未启用'), findsNothing);
    expect(find.text('nearDesk'), findsNothing);
    await tester.tap(find.text('路由器'));
    await tester.pumpAndSettle();
    expect(find.textContaining('管理地址'), findsOneWidget);
    expect(find.textContaining('IPv6 直连'), findsOneWidget);
    await tester.tap(find.text('复制内容'));
    await tester.pumpAndSettle();
    expect(copied, isNull);
    fail = false;
    await tester.tap(find.text('复制失败，重试'));
    await tester.pumpAndSettle();
    expect(copied, contains('管理地址'));
    expect(copied, isNot(contains('启用 IPv6 P2P 连接')));
    expect(find.text('已复制'), findsOneWidget);
    expect(network.checks, 0);
  });

  test(
      'do not confuse an unused adapter or missing prefix with a disabled active adapter',
      () {
    network.report['has_public_ipv6'] = true;
    expect(Ipv6Guide.forNetwork(network.report), isNull);
    network.report['has_public_ipv6'] = false;
    network.report['blockers'] = [
      'adapter_binding_disabled',
      'probe_unverified'
    ];
    expect(Ipv6Guide.forNetwork(network.report), isNull);
    network.report['blockers'] = ['no_usable_address'];
    expect(Ipv6Guide.forNetwork(network.report), Ipv6Guide.network);
    network.report.remove('has_public_ipv6');
    expect(Ipv6Guide.forNetwork(network.report), isNull);
  });
}
