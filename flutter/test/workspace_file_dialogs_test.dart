import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/workspace_file_dialogs.dart';

class FileSession extends Fake implements FFI {
  @override final FileDialogManager dialogManager = FileDialogManager();
}

class FileDialogManager extends OverlayDialogManager {
  String? loadingText;
  @override
  String showLoading(String text, {bool clickMaskDismiss = false,
      bool showCancel = true, VoidCallback? onCancel, String? tag}) {
    loadingText = text;
    return 'loading';
  }
}
void main() {
  testWidgets('cancel a file password prompt leaves the workspace open', (tester) async {
    final errors = <String>[];
    final session = FileSession();
    await tester.pumpWidget(MaterialApp(navigatorKey:globalKey,
      home:const Scaffold(body:Text('File workspace stays open'))));
    final dialogs = WorkspaceFileDialogs(session, '1500395235', errors.add,
        labelFor: (id) {
      expect(id, '1500395235');
      return 'desktop-kj27al7';
    });
    expect(dialogs.handle({'type':'input-password'}),isTrue);
    await tester.pumpAndSettle();
    expect(find.text('连接 desktop-kj27al7'), findsOneWidget);
    expect(find.textContaining('1500395235'), findsNothing);
    expect(find.text('记住密码'),findsOneWidget);
    await tester.tap(find.text('取消'));await tester.pumpAndSettle();
    expect(errors,['已取消文件连接']);
    expect(find.text('File workspace stays open'),findsOneWidget);
    expect(tester.takeException(),isNull);
    expect(dialogs.handle({'type':'error','title':'Connection Error','text':'offline'}),isTrue);
    expect(errors.last,contains('offline'));
    expect(find.text('File workspace stays open'),findsOneWidget);
    dialogs.handle({'type': 'input-2fa'});
    await tester.pumpAndSettle();
    expect(find.text('验证 desktop-kj27al7'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();
    dialogs.handle({'type': 'wait-remote-accept-nook'});
    expect(session.dialogManager.loadingText, '等待 desktop-kj27al7 允许文件访问');
  });
}
