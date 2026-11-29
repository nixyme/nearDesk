import 'dart:io';
import 'dart:ui' as ui;
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/desktop/pages/workspace_preferences.dart';
import 'package:flutter_hbb/desktop/pages/workspace_local_access.dart';

const sections = [
  WorkspaceSettingsSection(
      id: 'general',
      label: '常规',
      description: '外观、语言与本机使用偏好。',
      icon: Icons.settings_outlined),
  WorkspaceSettingsSection(
      id: 'security',
      label: '安全',
      description: '管理连接验证与访问本机的权限。',
      icon: Icons.shield_outlined),
  WorkspaceSettingsSection(
      id: 'network',
      label: '网络',
      description: '管理本机连接方式、服务器与网络选项。',
      icon: Icons.link),
  WorkspaceSettingsSection(
      id: 'display',
      label: '显示',
      description: '设置远程会话默认的画面与交互方式。',
      icon: Icons.desktop_windows_outlined),
  WorkspaceSettingsSection(
      id: 'about',
      label: '关于',
      description: '查看版本与更新。',
      icon: Icons.info_outline),
];

void size(WidgetTester tester, Size size) {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
}

Widget settings(
    {Brightness brightness = Brightness.light,
    Key? boundary,
    ValueChanged<int>? changed,
    VoidCallback? back}) {
  var selected = 0;
  return MaterialApp(
      theme: ThemeData(brightness: brightness),
      home: RepaintBoundary(
          key: boundary,
          child: WorkspacePreferencesTheme(
              child: StatefulBuilder(
                  builder: (context, setState) => WorkspaceSettingsView(
                      sections: sections,
                      selected: selected,
                      onBack: back ?? () {},
                      onSelect: (index) {
                        setState(() => selected = index);
                        changed?.call(index);
                      },
                      child: ListView(children: [
                        WorkspaceSettingsCard(title: '主题', children: [
                          for (final theme in ['浅色', '深色', '跟随系统'])
                            RadioListTile<String>(
                                title: Text(theme,
                                    style: const TextStyle(fontSize: 13)),
                                value: theme,
                                groupValue: '跟随系统',
                                onChanged: (_) {}),
                        ]),
                        WorkspaceSettingsCard(title: '语言', children: [
                          DropdownButtonFormField<String>(
                              value: '简体中文',
                              items: const [
                                DropdownMenuItem(
                                    value: '简体中文', child: Text('简体中文'))
                              ],
                              onChanged: (_) {}),
                        ]),
                        WorkspaceSettingsCard(title: '使用偏好', children: [
                          SwitchListTile(
                              title: const Text('启动后最小化',
                                  style: TextStyle(fontSize: 13)),
                              value: false,
                              onChanged: (_) {}),
                          CheckboxListTile(
                              title: const Text('在关闭窗口后保留后台连接',
                                  style: TextStyle(fontSize: 13)),
                              value: true,
                              onChanged: (_) {}),
                        ]),
                      ]))))));
}

void main() {
  testWidgets(
      'settings navigation and return work at narrow and wide sizes in both themes',
      (tester) async {
    size(tester, const Size(640, 600));
    for (final brightness in Brightness.values) {
      for (final width in [640.0, 1000.0, 1440.0]) {
        var selected = -1, backs = 0;
        tester.view.physicalSize = Size(width, 760);
        await tester.pumpWidget(settings(
            brightness: brightness,
            changed: (index) => selected = index,
            back: () => backs++));
        await tester.pumpAndSettle();
        await tester.tap(find.byKey(const ValueKey('preferences-network')));
        await tester.pumpAndSettle();
        expect(selected, 2);
        expect(find.text(sections[2].description), findsOneWidget);
        await tester.tap(find.byKey(const ValueKey('preferences-back')));
        expect(backs, 1);
        expect(tester.takeException(), isNull, reason: '$width $brightness');
      }
    }
  });

  testWidgets(
      'local access preserves credential updates, copy and settings actions',
      (tester) async {
    size(tester, const Size(700, 560));
    final id = TextEditingController(text: '123456789');
    final password = TextEditingController(text: 'test-secret');
    addTearDown(id.dispose);
    addTearDown(password.dispose);
    final copied = <String>[];
    tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        copied.add((call.arguments as Map)['text'] as String);
      }
      return null;
    });
    addTearDown(() => tester.binding.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, null));
    var security = 0, network = 0;
    await tester.pumpWidget(MaterialApp(
        home: WorkspaceLocalAccessDialog(
            contentBuilder: (_) => WorkspaceLocalAccessView(
                id: id,
                password: password,
                acceptsConnections: true,
                oneTimePassword: true,
                refreshPassword: () async {
                  password.text = 'updated-test';
                },
                notices: const SizedBox(),
                status: const Text('连接服务就绪'),
                onSecurity: () => security++,
                onNetwork: () => network++))));
    await tester.pumpAndSettle();
    final field = find.byKey(const ValueKey('local-access-password'));
    expect(tester.widget<TextField>(field).obscureText, isTrue);
    await tester.tap(find.byKey(const ValueKey('local-copy-id')));
    await tester.pumpAndSettle();
    expect(copied, ['123456789']);
    await tester.tap(find.byKey(const ValueKey('local-password-visibility')));
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(field).obscureText, isFalse);
    expect(password.text, 'test-secret');
    await tester.tap(find.byTooltip('更新密码'));
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(field).controller!.text, 'updated-test');
    await tester
        .ensureVisible(find.byKey(const ValueKey('local-access-security')));
    await tester.tap(find.byKey(const ValueKey('local-access-security')));
    await tester.tap(find.byKey(const ValueKey('local-access-network')));
    expect(security, 1);
    expect(network, 1);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
      'local access omits unavailable passwords and locked settings entries',
      (tester) async {
    size(tester, const Size(640, 600));
    final id = TextEditingController(text: '123456789'),
        password = TextEditingController(text: '-');
    addTearDown(id.dispose);
    addTearDown(password.dispose);
    for (final accepts in [true, false]) {
      await tester.pumpWidget(MaterialApp(
          home: WorkspaceLocalAccessDialog(
              contentBuilder: (_) => WorkspaceLocalAccessView(
                  id: id,
                  password: password,
                  acceptsConnections: accepts,
                  oneTimePassword: false,
                  refreshPassword: () async {},
                  notices: const SizedBox(),
                  status: const Text('连接服务就绪')))));
      await tester.pumpAndSettle();
      expect(find.byKey(const ValueKey('local-access-id')),
          accepts ? findsOneWidget : findsNothing);
      expect(find.byKey(const ValueKey('local-access-password')), findsNothing);
      expect(
          find.byKey(const ValueKey('local-password-refresh')), findsNothing);
      expect(find.byKey(const ValueKey('local-access-security')), findsNothing);
      expect(find.byKey(const ValueKey('local-access-network')), findsNothing);
      expect(tester.takeException(), isNull);
    }
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('render preferences previews when requested', (tester) async {
    final output = Platform.environment['NEARDESK_PREFERENCES_PREVIEW'];
    if (output == null) return;
    await tester.runAsync(() async {
      for (final entry in {
        'Microsoft YaHei': 'msyh.ttc',
        'Consolas': 'consola.ttf'
      }.entries) {
        await (FontLoader(entry.key)
              ..addFont(Future.value(ByteData.sublistView(
                  await File('C:/Windows/Fonts/${entry.value}')
                      .readAsBytes()))))
            .load();
      }
      await (FontLoader('Barlow')
            ..addFont(rootBundle.load('assets/fonts/Barlow-Regular.ttf'))
            ..addFont(rootBundle.load('assets/fonts/Barlow-SemiBold.ttf')))
          .load();
      await (FontLoader('MaterialIcons')
            ..addFont(rootBundle.load('fonts/MaterialIcons-Regular.otf')))
          .load();
    });
    size(tester, const Size(1120, 820));
    final id = TextEditingController(text: '104829536'),
        password = TextEditingController(text: 'preview-only');
    addTearDown(id.dispose);
    addTearDown(password.dispose);
    for (final brightness in Brightness.values) {
      final key = GlobalKey();
      await tester.pumpWidget(settings(brightness: brightness, boundary: key));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await capture(tester, key, '$output-settings-${brightness.name}.png');
      await tester.pumpWidget(const SizedBox());
      await tester.pumpWidget(MaterialApp(
          theme: ThemeData(brightness: brightness),
          home: RepaintBoundary(
              key: key,
              child: WorkspaceLocalAccessDialog(
                  contentBuilder: (_) => WorkspaceLocalAccessView(
                      id: id,
                      password: password,
                      acceptsConnections: true,
                      oneTimePassword: true,
                      refreshPassword: () async {},
                      notices: const SizedBox(),
                      status: const Text('●  本机连接服务就绪',
                          style: TextStyle(fontSize: 12)),
                      onSecurity: () {},
                      onNetwork: () {})))));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      await capture(tester, key, '$output-local-access-${brightness.name}.png');
      await tester.pumpWidget(const SizedBox());
    }
  });
}

Future<void> capture(WidgetTester tester, GlobalKey key, String path) =>
    tester.runAsync(() async {
      final image = await (key.currentContext!.findRenderObject()!
              as RenderRepaintBoundary)
          .toImage(pixelRatio: 1);
      final bytes = await image.toByteData(format: ui.ImageByteFormat.png);
      await File(path).writeAsBytes(bytes!.buffer.asUint8List());
      image.dispose();
    });
