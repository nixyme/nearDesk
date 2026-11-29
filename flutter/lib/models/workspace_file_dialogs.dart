import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart' show CustomAlertDialog;
import 'model.dart';
import 'peer_auth_identity.dart';
import 'platform_model.dart';

/// Auth prompts belong to the hidden file session, not to the active desktop tab.
class WorkspaceFileDialogs {
  final FFI ffi;
  final String peer;
  final void Function(String) fail;
  final String Function(String) labelFor;
  WorkspaceFileDialogs(this.ffi, this.peer, this.fail, {this.labelFor = peerAuthLabel});
  bool handle(Map<String, dynamic> event) {
    final type = event['type']?.toString() ?? '';
    if (type == 'input-password' ||
        type == 're-input-password' ||
        type == 'input-2fa') {
      unawaited(_prompt(type));
    } else if (type == 'wait-remote-accept-nook') {
      ffi.dialogManager.dismissAll();
      ffi.dialogManager
          .showLoading('等待 ${labelFor(peer)} 允许文件访问', onCancel: () => fail('已取消连接'));
    } else if (type == 'success' || type == 'connecting') {
      // The file page already owns connection/progress feedback.
    } else {
      fail('${event['title'] ?? '文件连接失败'}: ${event['text'] ?? type}');
    }
    return true;
  }

  Future<void> _prompt(String type) async {
    final text = TextEditingController();
    var remember = true;
    final twoFactor = type == 'input-2fa';
    final label = labelFor(peer);
    ffi.dialogManager.dismissAll();
    try {
      await ffi.dialogManager.show((setState, close, context) =>
          CustomAlertDialog(
              title: Text(twoFactor ? '验证 $label' : '连接 $label'),
              content: SizedBox(
                  width: 360,
                  child: Column(mainAxisSize: MainAxisSize.min, children: [
                    if (type == 're-input-password') const Text('密码不正确，请重新输入。'),
                    TextField(
                        controller: text,
                        autofocus: true,
                        obscureText: !twoFactor,
                        decoration: InputDecoration(
                            labelText: twoFactor ? '两步验证码' : '对方 NearDesk 密码')),
                    CheckboxListTile(
                        contentPadding: EdgeInsets.zero,
                        value: remember,
                        onChanged: (v) => setState(() => remember = v ?? false),
                        title: Text(twoFactor ? '信任此设备' : '记住密码')),
                  ])),
              actions: [
                TextButton(
                    onPressed: () {
                      close();
                      fail('已取消文件连接');
                    },
                    child: const Text('取消')),
                FilledButton(
                    onPressed: () async {
                      if (text.text.isEmpty) return;
                      try {
                        if (twoFactor) {
                          await bind.sessionSend2Fa(
                              sessionId: ffi.sessionId,
                              code: text.text.trim(),
                              trustThisDevice: remember);
                        } else {
                          await bind.sessionLogin(
                              sessionId: ffi.sessionId,
                              osUsername: '',
                              osPassword: '',
                              password: text.text,
                              remember: remember);
                        }
                        close();
                      } catch (e) {
                        close();
                        fail('登录失败：$e');
                      }
                    },
                    child: const Text('连接')),
              ]));
    } catch (e) {
      fail('无法显示连接认证：$e');
    } finally {
      text.dispose();
    }
  }
}
