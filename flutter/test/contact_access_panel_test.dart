import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/contact_access_panel.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';

void main() {
  testWidgets('bandwidth sharing needs a separate opt-in even with all access', (tester) async {
    Map? saved;
    await tester.pumpWidget(MaterialApp(home: Scaffold(body: SingleChildScrollView(
      child: ContactAccessPanel(
        host: const WorkspaceHost(id: 'peer', name: '我的电脑'),
        request: (request) async {
          if (request['op'] == 'save') saved = request['rule'];
          if (request['op'] == 'reset') saved = null;
          return {'revision': '1', 'verified_key': 'verified',
            'device_relay_supported': true, 'rule': saved};
        },
      ),
    ))));
    await tester.pumpAndSettle();
    final relay = find.byKey(const ValueKey('contact-device-relay'));
    Future<void> tap(Finder item) async {
      await tester.ensureVisible(item);
      await tester.tap(item);
      await tester.pumpAndSettle();
    }
    await tap(find.byKey(const ValueKey('contact-access-allow-all')));
    expect(tester.widget<SwitchListTile>(relay).value, isFalse);
    await tap(relay);
    await tap(find.byKey(const ValueKey('contact-access-save')));
    expect(saved!['device_relay'], isTrue);
    await tap(find.text('恢复默认权限'));
    expect(tester.widget<SwitchListTile>(relay).value, isFalse);
  });
  testWidgets('unverified contacts cannot publish permissions', (tester) async {
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: SingleChildScrollView(
                child: ContactAccessPanel(
                    host: const WorkspaceHost(id: 'peer', name: '外场电脑'),
                    request: (_) async => {
                          'revision': 'initial',
                          'verified_key': '',
                          'rule': null
                        })))));
    await tester.pumpAndSettle();
    expect(find.textContaining('尚未验证此设备身份'), findsOneWidget);
    expect(
        tester
            .widget<FilledButton>(
                find.byKey(const ValueKey('contact-access-save')))
            .onPressed,
        isNull);
  });
  testWidgets(
      'save targets the contact with the loaded revision; failures do not claim success',
      (tester) async {
    tester.view.physicalSize = const Size(900, 1200);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final requests = <Map<String, dynamic>>[];
    bool fail = true;
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: SingleChildScrollView(
                child: ContactAccessPanel(
                    host: const WorkspaceHost(id: 'field', name: '外场电脑'),
                    request: (r) async {
                      requests.add(r);
                      if (r['op'] == 'load') {
                        return {
                          'revision': 'v1',
                          'verified_key': 'verified-device',
                          'rule': null
                        };
                      }
                      if (fail) return {'error': '权限保存失败'};
                      return {
                        'revision': 'v2',
                        'verified_key': 'verified-device',
                        'rule': r['rule']
                      };
                    })))));
    await tester.pumpAndSettle();
    await tester.tap(find.text('终端与外接设备'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('执行终端命令'));
    await tester.pump();
    await tester
        .ensureVisible(find.byKey(const ValueKey('contact-access-save')));
    await tester.tap(find.byKey(const ValueKey('contact-access-save')));
    await tester.pumpAndSettle();
    expect(find.textContaining('权限保存失败'), findsOneWidget);
    expect(find.textContaining('权限已保存'), findsNothing);
    expect(requests.last['peer'], 'field');
    expect(requests.last['revision'], 'v1');
    expect((requests.last['rule'] as Map)['permissions']['terminal'], isFalse);
    fail = false;
    await tester.tap(find.byKey(const ValueKey('contact-access-save')));
    await tester.pumpAndSettle();
    expect(find.textContaining('权限已保存'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('group selection preserves permissions in other groups',
      (tester) async {
    final initial = <String, bool>{
      'desktop': true,
      'keyboard': false,
      'recording': true,
      'file': true,
      'clipboard': false,
      'printer': true,
      'terminal': true,
      'tunnel': true,
      'audio': true,
      'camera': true,
      'restart': true,
      'block-input': true,
      'privacy-mode': true,
    };
    Map<String, dynamic>? saved;
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: SingleChildScrollView(
                child: ContactAccessPanel(
                    host: const WorkspaceHost(id: 'field', name: '外场电脑'),
                    request: (r) async {
                      if (r['op'] == 'save') saved = r;
                      return {
                        'revision': 'v1',
                        'verified_key': 'verified-device',
                        'rule': r['rule'] ??
                            {
                              'key': 'verified-device',
                              'allowed': true,
                              'permissions': initial,
                            }
                      };
                    })))));
    await tester.pumpAndSettle();
    final desktop = find.byKey(const ValueKey('contact-access-select-desktop'));
    expect(tester.widget<Checkbox>(desktop).value, isNull);
    await tester.tap(desktop);
    await tester.pump();
    expect(tester.widget<Checkbox>(desktop).value, isTrue);
    final files = find.byKey(const ValueKey('contact-access-select-files'));
    expect(tester.widget<Checkbox>(files).value, isNull);
    await tester.tap(find.text('桌面操作'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('录制远程会话'));
    await tester.pump();
    expect(tester.widget<Checkbox>(desktop).value, isNull);
    await tester
        .ensureVisible(find.byKey(const ValueKey('contact-access-save')));
    await tester.tap(find.byKey(const ValueKey('contact-access-save')));
    await tester.pumpAndSettle();
    expect((saved!['rule'] as Map)['permissions'],
        {...initial, 'keyboard': true, 'recording': false});
    expect(tester.takeException(), isNull);
  });

  testWidgets(
      'pausing retains choices; allow all restores access in one action',
      (tester) async {
    tester.view.physicalSize = const Size(420, 760);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    Map<String, dynamic>? saved;
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: SingleChildScrollView(
                child: ContactAccessPanel(
                    host: const WorkspaceHost(id: 'field', name: '团队电脑'),
                    request: (r) async {
                      if (r['op'] == 'save') saved = r;
                      return {
                        'revision': 'v1',
                        'verified_key': 'verified-device',
                        'rule': r['rule'],
                      };
                    })))));
    await tester.pumpAndSettle();
    final files = find.byKey(const ValueKey('contact-access-select-files'));
    await tester.tap(files);
    await tester.pump();
    expect(tester.widget<Checkbox>(files).value, isFalse);
    await tester.tap(find.byKey(const ValueKey('contact-access-allowed')));
    await tester.pump();
    expect(tester.widget<Checkbox>(files).onChanged, isNull);
    expect(tester.widget<Checkbox>(files).value, isFalse);
    await tester.tap(find.byKey(const ValueKey('contact-access-allow-all')));
    await tester.pump();
    expect(tester.widget<Checkbox>(files).value, isTrue);
    expect(tester.widget<Checkbox>(files).onChanged, isNotNull);
    await tester
        .ensureVisible(find.byKey(const ValueKey('contact-access-save')));
    await tester.tap(find.byKey(const ValueKey('contact-access-save')));
    await tester.pumpAndSettle();
    expect((saved!['rule'] as Map)['allowed'], isTrue);
    final permissions = (saved!['rule'] as Map)['permissions'] as Map;
    expect(permissions.length, 13);
    expect(permissions.values, everyElement(isTrue));
    expect(tester.takeException(), isNull);
  });
}
