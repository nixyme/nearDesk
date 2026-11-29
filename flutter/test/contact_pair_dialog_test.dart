import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/contact_pair_dialog.dart';

void main() {
  testWidgets('verifying a known computer keeps the displayed hostname bound to its ID',
      (tester) async {
    ContactCredentials? credentials;
    await tester.pumpWidget(MaterialApp(home: Builder(builder: (context) =>
        TextButton(onPressed: () async {
          credentials = await showDialog<ContactCredentials>(context: context,
              builder: (_) => const ContactPairDialog(
                  initialId: '1500395235', targetName: 'desktop-kj27al7'));
        }, child: const Text('Open')))));
    await tester.tap(find.text('Open'));
    await tester.pumpAndSettle();
    expect(find.text('验证 desktop-kj27al7'), findsOneWidget);
    expect(find.byKey(const ValueKey('contact-code')), findsNothing);
    await tester.enterText(find.byKey(const ValueKey('contact-password')), 'test-only');
    await tester.tap(find.text('验证并连接'));
    await tester.pumpAndSettle();
    expect(credentials?.id, '1500395235');
  });

  testWidgets('adding a contact requires both code and password', (tester) async {
    ContactCredentials? credentials;
    await tester.pumpWidget(MaterialApp(home: Builder(builder: (context) =>
        TextButton(onPressed: () async {
          credentials = await showDialog<ContactCredentials>(context: context,
              builder: (_) => const ContactPairDialog(localId: '104829536'));
        }, child: const Text('Add')))));
    await tester.tap(find.text('Add'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('验证并添加'));
    await tester.pumpAndSettle();
    expect(find.text('请输入有效的 NearDesk 连接码'), findsOneWidget);
    expect(find.text('请输入对方密码'), findsOneWidget);
    expect(credentials, isNull);
    await tester.enterText(find.byKey(const ValueKey('contact-code')), '194 483 1557');
    await tester.tap(find.text('验证并添加'));
    await tester.pumpAndSettle();
    expect(credentials, isNull);
    expect(find.text('请输入对方密码'), findsOneWidget);
    await tester.enterText(find.byKey(const ValueKey('contact-password')), 'test-only');
    await tester.enterText(find.byKey(const ValueKey('contact-code')), '104 829 536');
    await tester.tap(find.text('验证并添加'));
    await tester.pumpAndSettle();
    expect(credentials, isNull);
    expect(find.text('这是本机的连接码'), findsOneWidget);
    await tester.enterText(find.byKey(const ValueKey('contact-code')), '194 483 1557');
    expect(tester.widget<TextField>(find.descendant(
        of: find.byKey(const ValueKey('contact-password')),
        matching: find.byType(TextField))).obscureText, isTrue);
    await tester.tap(find.text('验证并添加'));
    await tester.pumpAndSettle();
    expect(credentials?.id, '1944831557');
    expect(credentials?.password, 'test-only');
    expect(find.byType(ContactPairDialog), findsNothing);
    expect(tester.takeException(), isNull);
  });
}
