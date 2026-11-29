import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/widgets/sync_volume_space.dart';

void main() {
  Widget view(String root, Future<String> Function(String) query) =>
      MaterialApp(home: SyncVolumeSpace(root: root, readVolume: query));

  testWidgets('rebuilds do not query the disk and a full disk stays visible',
      (tester) async {
    var reads = 0;
    Future<String> query(String _) async => ++reads == 1
        ? '{"available":0,"total":1073741824}'
        : '{"available":1048576,"total":1073741824}';
    await tester.pumpWidget(view('/a', query));
    await tester.pump();
    expect(find.text('本机磁盘可用 0.00 B，共 1.00 GB'), findsOneWidget);
    await tester.pumpWidget(view('/a', query));
    expect(reads, 1);
    await tester.pump(const Duration(minutes: 1));
    await tester.pump();
    expect(find.text('本机磁盘可用 1.00 MB，共 1.00 GB'), findsOneWidget);
    expect(reads, 2);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(minutes: 2));
    expect(reads, 2);
  });

  testWidgets('an older directory response cannot replace an unavailable one',
      (tester) async {
    final old = Completer<String>();
    Future<String> query(String root) =>
        root == '/old' ? old.future : Future.value('');
    await tester.pumpWidget(view('/old', query));
    await tester.pumpWidget(view('/disconnected', query));
    await tester.pump();
    expect(find.text('本机磁盘空间暂不可用'), findsOneWidget);
    old.complete('{"available":1,"total":2}');
    await tester.pump();
    expect(find.text('本机磁盘空间暂不可用'), findsOneWidget);
  });
}
