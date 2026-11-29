import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/widgets/split_button.dart';

void main() {
  testWidgets('main half runs the action and the arrow opens alternatives',
      (tester) async {
    var main = 0;
    String? chosen;
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: Center(
                child: SplitButton<String>(
                    icon: Icons.upload_file_outlined,
                    label: '发送文件',
                    onPressed: () => main++,
                    onSelected: (value) => chosen = value,
                    actions: const [
                      SplitButtonAction(
                          value: 'folder',
                          icon: Icons.drive_folder_upload_outlined,
                          label: '发送文件夹'),
                    ])))));

    await tester.tap(find.text('发送文件'));
    expect(main, 1);
    expect(chosen, isNull);

    await tester.tap(find.byTooltip('更多操作'));
    await tester.pumpAndSettle();
    expect(find.text('发送文件夹'), findsOneWidget);
    await tester.tap(find.text('发送文件夹'));
    await tester.pumpAndSettle();
    expect(chosen, 'folder');
    expect(main, 1, reason: 'A menu choice must not rerun the main action.');
  });

  testWidgets('the arrow stays usable when only the main action is disabled',
      (tester) async {
    String? chosen;
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: Center(
                child: SplitButton<String>(
                    label: '发送',
                    onPressed: null,
                    menuEnabled: true,
                    onSelected: (value) => chosen = value,
                    actions: const [
                      SplitButtonAction(
                          value: 'file',
                          icon: Icons.upload_file_outlined,
                          label: '发送文件…'),
                    ])))));

    await tester.tap(find.byTooltip('更多操作'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('发送文件…'));
    await tester.pumpAndSettle();
    expect(chosen, 'file');
  });

  testWidgets('an empty action list renders no arrow', (tester) async {
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: SplitButton<String>(
                icon: Icons.terminal,
                label: '远程终端',
                onPressed: () {},
                onSelected: (_) {},
                actions: const []))));
    expect(find.byIcon(Icons.expand_more), findsNothing);
  });
}
