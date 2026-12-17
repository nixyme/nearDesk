import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/workspace_sessions.dart';
import 'package:flutter_hbb/main.dart' show initEnv;
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:get/get.dart';
import 'package:window_manager/window_manager.dart';

final testClients = [
  Client(0, false, false, false, "UserAAAAAA", "123123123", true, false, false),
  Client(1, false, false, false, "UserBBBBB", "221123123", true, false, false),
  Client(2, false, false, false, "UserC", "331123123", true, false, false),
  Client(3, false, false, false, "UserDDDDDDDDDDDd", "441123123", true, false,
      false)
];

/// flutter run -d {platform} -t test/cm_demo.dart to test cm
void main() async {
  isTest = true;
  WidgetsFlutterBinding.ensureInitialized();
  await windowManager.ensureInitialized();
  await initEnv(kAppTypeMain);
  gFFI.serverModel.clients.addAll(testClients);

  runApp(GetMaterialApp(
      debugShowCheckedModeBanner: false,
      theme: MyTheme.lightTheme,
      darkTheme: MyTheme.darkTheme,
      themeMode: MyTheme.currentThemeMode(),
      localizationsDelegates: const [
        GlobalMaterialLocalizations.delegate,
        GlobalWidgetsLocalizations.delegate,
        GlobalCupertinoLocalizations.delegate,
      ],
      supportedLocales: supportedLocales,
      home: Scaffold(
          body: WorkspaceSessions(clients: gFFI.serverModel.clients, hosts: const []))));
  const options = WindowOptions(
    size: Size(760, 720),
    title: 'NearDesk · 会话演示',
  );
  await windowManager.waitUntilReadyToShow(options, () async {
    await windowManager.setAlignment(Alignment.topRight);
    await windowManager.setOpacity(1);
    await windowManager.show();
    await windowManager.focus();
  });
}
