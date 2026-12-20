import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common/desk_tokens.dart';
import 'package:flutter_hbb/desktop/pages/contact_pair_dialog.dart';
import 'package:flutter_hbb/desktop/pages/contact_tools_panel.dart';
import 'package:flutter_hbb/desktop/pages/desktop_setting_page.dart';
import 'package:flutter_hbb/desktop/pages/local_ssh_profiles.dart';
import 'package:flutter_hbb/desktop/pages/privacy_settings.dart';
import 'package:flutter_hbb/desktop/pages/sync_folders_page.dart';
import 'package:flutter_hbb/desktop/pages/workspace_data.dart';
import 'package:flutter_hbb/desktop/pages/workspace_files_panel.dart';
import 'package:flutter_hbb/desktop/pages/workspace_local_access.dart';
import 'package:flutter_hbb/desktop/pages/workspace_preferences.dart';
import 'package:flutter_hbb/desktop/pages/workspace_sessions.dart';
import 'package:flutter_hbb/desktop/widgets/mcp_registration.dart';
import 'package:flutter_hbb/desktop/widgets/session_diagnostics.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/contact_model.dart';
import 'package:flutter_hbb/models/folder_sync_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/native_model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_test/flutter_test.dart';

class _AboutPreviewBinding implements RustdeskImpl {
  static const _translations = {
    'Version': '版本',
    'Build Date': '构建日期',
    'Fingerprint': '指纹',
    'ID': 'ID',
    'Copy': '复制',
    'Copied': '已复制',
    'Slogan_tip': '在这个混乱的世界中，用心制作！',
    'Automatically download updates': '自动下载更新',
    'Will update when idle': '等待空闲后自动更新',
    'Status': '状态',
    'Finished': '完成',
    'Check for updates': '检查更新',
    'Roll back to previous version': '回退到上一版本',
    'Installed version': '已安装版本',
    'Downloaded version': '已下载版本',
    'Previous version': '上一版本',
    'Home': '主页',
    'Settings': '设置',
  };

  @override
  dynamic noSuchMethod(Invocation call) {
    if (call.memberName == #translate) {
      final key = call.namedArguments[#name] as String;
      return _translations[key] ?? key;
    }
    if (call.memberName == #isOutgoingOnly ||
        call.memberName == #isIncomingOnly ||
        call.memberName == #isDisableSettings ||
        call.memberName == #isDisableAccount) {
      return false;
    }
    if (call.memberName == #mainGetBuildinOption) return '';
    if (call.memberName == #mainGetAppNameSync) return 'NearDesk';
    if (call.memberName == #getDoubleClickTime) return 500;
    if (call.memberName == #mainGetLicense) return Future.value('');
    if (call.memberName == #mainGetVersion) return Future.value('1.5.177');
    if (call.memberName == #mainGetBuildDate) {
      return Future.value('2026-12-14 10:37');
    }
    if (call.memberName == #mainGetFingerprint) {
      return Future.value(
          '3e2d 1043 7fb8 0e01 fe04 a6b5 8796 b848 fcc8 a5af 0af3 6432 9052 1917 8f2c 3e9b');
    }
    if (call.memberName == #mainGetMyId) return Future.value('1187411479');
    if (call.memberName == #mainGetCommon &&
        call.namedArguments[#key] == 'local-ssh-status') {
      return Future.value(jsonEncode({'ca': true, 'password_off': true}));
    }
    if (call.memberName == #mainGetCommon &&
        call.namedArguments[#key] == 'quick-inbox-directory') {
      return Future.value(r'D:\NearDeskReceived');
    }
    if (call.memberName == #mainUpdateStatus) {
      return Future.value(jsonEncode({
        'state': 'applied',
        'enabled': true,
        'host_version': '1.5.177',
        'downloaded_version': '1.5.177',
        'previous_version': '1.5.176',
        'running_digest': 'current-digest',
        'can_rollback': true,
      }));
    }
    return super.noSuchMethod(call);
  }
}

class _NoopSyncRun extends FolderSyncRun {
  final _done = Completer<Map<String, dynamic>>();
  @override
  Future<Map<String, dynamic>> get result => _done.future;
  @override
  void cancel() {}
}

class _FakeQuality extends ChangeNotifier implements QualityMonitorModel {
  @override
  final data = QualityMonitorData()
    ..fps = '60'
    ..speed = '14.8 MB/s'
    ..targetBitrate = '18500'
    ..delay = '14'
    ..receiveLoss = '0.0'
    ..codecFormat = 'HEVC'
    ..chroma = '4:4:4';

  @override
  String? get transport => 'IPv6 UDP (Direct)';

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

double _contrast(Color a, Color b) {
  final levels = [a.computeLuminance(), b.computeLuminance()]..sort();
  return (levels.last + 0.05) / (levels.first + 0.05);
}

Future<void> _loadPreviewFonts(WidgetTester tester) => tester.runAsync(() async {
      await (FontLoader('Barlow')
            ..addFont(rootBundle.load('assets/fonts/Barlow-Regular.ttf'))
            ..addFont(rootBundle.load('assets/fonts/Barlow-SemiBold.ttf')))
          .load();
      await (FontLoader('MaterialIcons')
            ..addFont(rootBundle.load('fonts/MaterialIcons-Regular.otf')))
          .load();
      for (final entry in {
        'Microsoft YaHei': 'msyh.ttc',
        'Consolas': 'consola.ttf',
      }.entries) {
        final file = File('C:/Windows/Fonts/${entry.value}');
        if (file.existsSync()) {
          await (FontLoader(entry.key)
                ..addFont(Future.value(
                    ByteData.sublistView(await file.readAsBytes()))))
              .load();
        }
      }
    });

Future<void> _capture(WidgetTester tester, GlobalKey key, String path) =>
    tester.runAsync(() async {
      final image = await (key.currentContext!.findRenderObject()!
              as RenderRepaintBoundary)
          .toImage(pixelRatio: 1);
      final bytes = await image.toByteData(format: ui.ImageByteFormat.png);
      await File(path).writeAsBytes(bytes!.buffer.asUint8List());
      image.dispose();
    });

void main() {
  test('brand palette meets WCAG AA contrast across light and dark modes', () {
    expect(DeskTokens.navy, const Color(0xFF203653));
    expect(DeskTokens.cyan, const Color(0xFF45DCE6));
    expect(const DeskPalette(true).surface, const Color(0xFF1C2637));
    expect(const DeskPalette(true).background, const Color(0xFF111A28));
    for (final dark in [false, true]) {
      final p = DeskPalette(dark);
      expect(_contrast(p.text, p.surface), greaterThanOrEqualTo(12.0));
      expect(_contrast(p.muted, p.surface), greaterThanOrEqualTo(4.5));
      expect(_contrast(p.accent, p.surface), greaterThanOrEqualTo(4.5));
      expect(_contrast(p.ctaFg, p.ctaBg), greaterThanOrEqualTo(7.0));
      expect(_contrast(p.railIconActive, p.railBg), greaterThanOrEqualTo(5.0));
      expect(_contrast(p.railMuted, p.railBg), greaterThanOrEqualTo(4.5));
    }
  });

  testWidgets('redesigned pages and dialogs render cleanly in both themes',
      (tester) async {
    tester.view.physicalSize = const Size(1100, 820);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final output = Platform.environment['NEARDESK_GALLERY_PREVIEW'];
    if (output != null) await _loadPreviewFonts(tester);

    const previewHosts = [
      WorkspaceHost(
          id: '521851960',
          name: 'pc9950',
          hostname: 'desktop-9950x',
          addresses: '192.168.0.130',
          standbyTransport: 'IPv6 直连',
          online: true),
      WorkspaceHost(
          id: '802641975',
          name: '户外调试笔记本',
          hostname: 'laptop-285h',
          addresses: '192.168.0.142',
          online: false),
    ];
    final sampleFolder = SyncFolder(
      id: 'work',
      name: '飞控工程资料',
      owner: '104829536',
      revision: 3,
      mode: 'both',
      interval: 30,
      paused: false,
      participants: const [
        SyncTarget(peer: '104829536', root: r'D:\Work\AIFPV', hostname: 'DESKTOP-TAO'),
        SyncTarget(peer: '521851960', root: r'D:\Sync\AIFPV', hostname: 'desktop-9950x'),
      ],
    );
    final sharedFolder = SyncFolder(
      id: 'shared',
      name: 'NearDeskSync',
      owner: '521851960',
      revision: 2,
      mode: 'both',
      interval: 300,
      paused: false,
      participants: const [
        SyncTarget(peer: '521851960', root: r'D:\NearDeskSync', hostname: 'desktop-9950x'),
        SyncTarget(peer: '104829536', root: r'D:\NearDeskSync', hostname: 'DESKTOP-TAO'),
      ],
    );
    final syncModel = FolderSyncModel(
      read: () async => jsonEncode([sharedFolder.toJson(), sampleFolder.toJson()]),
      write: (_, __, ___) async {},
      execute: (pair) {
        final run = _NoopSyncRun();
        if (pair.folderId == 'shared') run._done.complete({});
        return run;
      },
      localId: () => '104829536',
    );
    addTearDown(syncModel.dispose);
    await syncModel.load(schedule: false);
    syncModel.syncNow('shared');

    final activeClient = Client.fromJson(
      (Client(1, true, false, false, 'Admin', '521851960', false, false, false)
            ..isFileTransfer = true)
          .toJson()
        ..['hostname'] = 'desktop-9950x',
    );
    final endedClient = Client.fromJson(
      (Client(2, true, false, false, 'Field', '802641975', false, false, false)
            ..isTerminal = true
            ..disconnected = true)
          .toJson()
        ..['hostname'] = 'laptop-285h',
    );
    final quality = _FakeQuality();
    addTearDown(quality.dispose);

    final key = GlobalKey();
    for (final brightness in Brightness.values) {
      final theme = DeskTokens.theme(
          ThemeData(brightness: brightness, useMaterial3: false));

      await tester.pumpWidget(MaterialApp(
        theme: theme,
        home: RepaintBoundary(
          key: key,
          child: Scaffold(
            body: SyncFoldersPage(
              model: syncModel,
              hosts: previewHosts,
              openRemoteFolder: (_, __) async {},
            ),
          ),
        ),
      ));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 100));
      expect(tester.takeException(), isNull);
      if (output != null) {
        await _capture(tester, key, '$output-sync-${brightness.name}.png');
      }

      await tester.pumpWidget(MaterialApp(
        theme: theme,
        home: RepaintBoundary(
          key: key,
          child: Scaffold(
            body: WorkspaceSessions(
              clients: [activeClient, endedClient],
              hosts: previewHosts,
            ),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      if (output != null) {
        await _capture(tester, key, '$output-sessions-${brightness.name}.png');
      }

      await tester.pumpWidget(MaterialApp(
        theme: theme,
        home: RepaintBoundary(
          key: key,
          child: Scaffold(
            body: PrivacySettings(
              advanced: const Padding(
                padding: EdgeInsets.only(bottom: 8),
                child: Text('允许配置自建信令与高级连接选项'),
              ),
              query: (_) async => jsonEncode({
                'private': false,
                'records': 14,
                'journal': 3,
                'units': 28,
              }),
            ),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      if (output != null) {
        await _capture(tester, key, '$output-privacy-${brightness.name}.png');
      }

      await tester.pumpWidget(MaterialApp(
        theme: theme,
        home: RepaintBoundary(
          key: key,
          child: Scaffold(
            body: Padding(
              padding: const EdgeInsets.all(24),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        McpRegistrationCard(
                          load: () async => jsonEncode({'prompt': 'ok'}),
                        ),
                        const SizedBox(height: 16),
                        Padding(
                          padding: const EdgeInsets.symmetric(horizontal: 24),
                          child: SessionDiagnostics(
                            model: quality,
                            diagnose: () async => '本机检查未发现连接障碍',
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(width: 24),
                  SizedBox(
                    width: 440,
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: const [
                        ContactPairDialog(localId: '104829536'),
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      if (output != null) {
        await _capture(tester, key, '$output-dialogs-${brightness.name}.png');
      }

      await tester.pumpWidget(const SizedBox.shrink());

      PlatformFFI.instance.setBindingForTesting(_AboutPreviewBinding());
      await tester.pumpWidget(MaterialApp(
        theme: theme,
        home: RepaintBoundary(
          key: key,
          child: WorkspaceSettingsView(
            sections: const [
              WorkspaceSettingsSection(
                id: 'about',
                label: '关于',
                description: '查看 NearDesk MCP 版本、更新与许可信息。',
                icon: Icons.info_outline,
              ),
            ],
            selected: 0,
            onSelect: (_) {},
            onBack: () {},
            child: const DesktopAboutSettings(),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      if (output != null) {
        await _capture(tester, key, '$output-about-${brightness.name}.png');
      }

      await tester.pumpWidget(const SizedBox.shrink());

      final accessId = TextEditingController(text: '1 187 411 479');
      final accessPass = TextEditingController(text: 'secret12');
      addTearDown(accessId.dispose);
      addTearDown(accessPass.dispose);
      final p = DeskPalette(brightness == Brightness.dark);
      await tester.pumpWidget(MaterialApp(
        theme: theme,
        home: RepaintBoundary(
          key: key,
          child: WorkspaceSettingsView(
            sections: const [
              WorkspaceSettingsSection(
                id: 'localAccess',
                label: '本机连接与访问',
                description: '管理本机连接码、访问权限与远程终端。',
                icon: Icons.key_outlined,
              ),
            ],
            selected: 0,
            onSelect: (_) {},
            onBack: () {},
            child: ListView(
              padding: const EdgeInsets.only(bottom: 24),
              children: [
                WorkspaceSettingsCard(
                  title: '连接凭证',
                  children: [
                    WorkspaceLocalAccessView(
                      id: accessId,
                      password: accessPass,
                      acceptsConnections: true,
                      oneTimePassword: true,
                      embedded: true,
                      refreshPassword: () async {},
                      notices: const SizedBox.shrink(),
                      status: const SizedBox.shrink(),
                      onSecurity: () {},
                    ),
                  ],
                ),
                Align(
                  alignment: Alignment.topLeft,
                  child: Container(
                    constraints: const BoxConstraints(maxWidth: 840),
                    margin: const EdgeInsets.fromLTRB(24, 10, 24, 4),
                    decoration: BoxDecoration(
                      color: p.surface,
                      border: Border.all(color: p.border),
                      borderRadius: BorderRadius.circular(12),
                      boxShadow: p.cardShadow,
                    ),
                    child: Theme(
                      data: theme.copyWith(dividerColor: Colors.transparent),
                      child: ExpansionTile(
                        dense: true,
                        tilePadding: const EdgeInsets.symmetric(
                            horizontal: 20, vertical: 2),
                        shape: const Border(),
                        collapsedShape: const Border(),
                        title: Row(children: [
                          Text('允许谁访问本机',
                              style: TextStyle(
                                  color: p.text,
                                  fontSize: 14,
                                  fontWeight: FontWeight.w600)),
                          const SizedBox(width: 10),
                          DeskStatusBadge(
                              label: '2 台已知电脑',
                              color: p.muted,
                              backgroundColor: p.inset),
                        ]),
                        subtitle: Padding(
                          padding: const EdgeInsets.only(top: 2),
                          child: Text('展开按设备单独配置桌面、文件或终端访问权限',
                              style: TextStyle(color: p.muted, fontSize: 12)),
                        ),
                      ),
                    ),
                  ),
                ),
                WorkspaceSettingsCard(
                  title: '远程终端',
                  children: [
                    LocalSshProfiles(
                      showTitle: false,
                      read: () async => jsonEncode({
                        'windows': {'user': 'administrator', 'port': 2862},
                        'wsl': null,
                      }),
                      write: (_) async {},
                    ),
                  ],
                ),
              ],
            ),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      if (output != null) {
        await _capture(
            tester, key, '$output-local-access-page-${brightness.name}.png');
      }

      await tester.pumpWidget(const SizedBox.shrink());

      const windowChannel = MethodChannel('window_manager');
      tester.binding.defaultBinaryMessenger
          .setMockMethodCallHandler(windowChannel, (call) async {
        if (call.method == 'isMaximized') return false;
        return null;
      });
      addTearDown(() => tester.binding.defaultBinaryMessenger
          .setMockMethodCallHandler(windowChannel, null));
      final tabController = DesktopTabController(tabType: DesktopTabType.main);
      tabController.add(TabInfo(
        key: 'Home',
        label: 'Home',
        selectedIcon: Icons.home_sharp,
        unselectedIcon: Icons.home_outlined,
        closable: false,
        page: Container(color: p.surface),
      ));
      tabController.add(TabInfo(
        key: 'Settings',
        label: 'Settings',
        selectedIcon: Icons.build_sharp,
        unselectedIcon: Icons.build_outlined,
        page: Container(color: p.surface),
      ));
      await tester.pumpWidget(MaterialApp(
        theme: theme.copyWith(extensions: [
          ...theme.extensions.values,
          brightness == Brightness.dark ? TabbarTheme.dark : TabbarTheme.light,
        ]),
        home: RepaintBoundary(
          key: key,
          child: Scaffold(
            backgroundColor: p.railBg,
            body: DesktopTab(
              controller: tabController,
              showMinimize: false,
              showMaximize: false,
              showClose: false,
            ),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      await tester.pump(const Duration(milliseconds: 600));
      expect(tester.takeException(), isNull);
      final homeTabBox = tester.getSize(
          find.ancestor(of: find.text('主页'), matching: find.byType(InkWell)).first);
      expect(homeTabBox.height, greaterThanOrEqualTo(35.0));
      expect(homeTabBox.width, greaterThanOrEqualTo(124.0));
      if (output != null) {
        await _capture(tester, key, '$output-tabbar-${brightness.name}.png');
      }

      await tester.pumpWidget(const SizedBox.shrink());
      await tester.pump(const Duration(milliseconds: 600));
      tabController.state.value.pageController.dispose();
      tabController.state.value.scrollController.dispose();

      await tester.pumpWidget(MaterialApp(
        theme: theme,
        home: RepaintBoundary(
          key: key,
          child: WorkspaceSettingsView(
            sections: const [
              WorkspaceSettingsSection(
                id: 'receive',
                label: '文件接收',
                description: '设置本机默认接收目录。',
                icon: Icons.folder_special_outlined,
              ),
            ],
            selected: 0,
            onSelect: (_) {},
            onBack: () {},
            child: const FileReceiveSettings(embedded: true),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      if (output != null) {
        await _capture(tester, key, '$output-receive-${brightness.name}.png');
      }

      await tester.pumpWidget(const SizedBox.shrink());

      await tester.pumpWidget(MaterialApp(
        theme: theme,
        home: RepaintBoundary(
          key: key,
          child: Scaffold(
            backgroundColor: p.surface,
            body: SingleChildScrollView(
              padding: const EdgeInsets.all(24),
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 460),
                child: ContactConnectionPanel(
                  host: previewHosts.first,
                  onExtra: (_) {},
                  load: () async => const ContactConnectionPreferences(
                      rememberPassword: true, hasPassword: true),
                  remember: (v) async => ContactConnectionPreferences(
                      rememberPassword: v, hasPassword: v),
                  forget: () async => const ContactConnectionPreferences(
                      rememberPassword: false, hasPassword: false),
                ),
              ),
            ),
          ),
        ),
      ));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      if (output != null) {
        await _capture(
            tester, key, '$output-connection-panel-${brightness.name}.png');
      }

      await tester.pumpWidget(const SizedBox.shrink());
    }
  });
}
