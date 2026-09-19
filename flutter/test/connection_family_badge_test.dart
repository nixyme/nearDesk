import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/widgets/connection_family_badge.dart';

void main() {
  Widget badge(String stream) => MaterialApp(
        home: Scaffold(body: ConnectionFamilyBadge(streamType: stream)),
      );

  testWidgets('shows the family reported by the active transport', (tester) async {
    for (final stream in ['IPv6', 'UDP/IPv6', 'TCP/IPv6', 'WebRTC/IPv6']) {
      await tester.pumpWidget(badge(stream));
      expect(find.text('IPv6'), findsOneWidget);
      expect(find.text('IPv4'), findsNothing);
    }
    await tester.pumpWidget(badge('Relay/IPv4'));
    expect(find.text('IPv4'), findsOneWidget);
    expect(find.text('IPv6'), findsNothing);
  });

  testWidgets('unknown and reconnecting paths never claim IPv4', (tester) async {
    for (final stream in ['WebRTC', 'TCP', '']) {
      await tester.pumpWidget(badge(stream));
      expect(find.text('IPv4'), findsNothing);
      expect(find.text('IPv6'), findsNothing);
    }
  });

  testWidgets('each session badge keeps its own address family', (tester) async {
    await tester.pumpWidget(const MaterialApp(
      home: Row(children: [
        ConnectionFamilyBadge(streamType: 'UDP/IPv6'),
        ConnectionFamilyBadge(streamType: 'TCP/IPv4'),
      ]),
    ));
    expect(find.text('IPv6'), findsOneWidget);
    expect(find.text('IPv4'), findsOneWidget);
  });
}
