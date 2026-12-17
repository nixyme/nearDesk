import 'package:flutter/material.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter_hbb/desktop/widgets/conversation_markdown.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('only explicit HTTP links request confirmation and code stays literal', (tester) async {
    final fence = String.fromCharCodes([96, 96, 96]);
    final source = '**bold** [open](https://example.test/a) ![img](https://example.test/p) '
        '[bad](file:///test)\n${fence}text\n*literal*\n$fence';
    await tester.pumpWidget(MaterialApp(home: Scaffold(body:
        ConversationMarkdown(source, style: const TextStyle()))));
    final span = tester.widget<SelectableText>(find.byType(SelectableText)).textSpan!;
    final children = span.children!.cast<TextSpan>();
    expect(children.first.style?.fontWeight, FontWeight.bold);
    expect(span.toPlainText(), contains('*literal*'));
    expect(span.toPlainText(), contains('[bad](file:///test)'));
    expect(find.byType(Image), findsNothing);
    final link = children.singleWhere((s) => s.recognizer != null);
    (link.recognizer as TapGestureRecognizer).onTap!();
    await tester.pumpAndSettle();
    expect(find.text('https://example.test/a'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsNothing);
  });
}
