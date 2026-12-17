import 'package:flutter/material.dart';
import '../../common/desk_tokens.dart';
import 'workspace_data.dart';

class ContactCredentials {
  final String id, password;
  const ContactCredentials(this.id, this.password);
}

/// Credentials live only in this dialog and the native authentication call.
class ContactPairDialog extends StatefulWidget {
  final String initialId, localId;
  final String? targetName;
  const ContactPairDialog({this.initialId = '', this.localId = '', this.targetName, super.key});
  @override
  State<ContactPairDialog> createState() => _ContactPairDialogState();
}

class _ContactPairDialogState extends State<ContactPairDialog> {
  final _form = GlobalKey<FormState>();
  late final TextEditingController _id;
  final _password = TextEditingController();

  @override
  void initState() {
    super.initState();
    _id = TextEditingController(text: widget.initialId);
  }

  @override
  void dispose() {
    _id.dispose();
    _password.dispose();
    super.dispose();
  }

  void _submit() {
    if (_form.currentState!.validate()) {
      Navigator.pop(context,
          ContactCredentials(contactConnectionCode(_id.text)!, _password.text));
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = DeskPalette.of(context);
    return AlertDialog(
      scrollable: true,
      title: DeskSectionHeading(Icons.person_add_alt_1_outlined,
          widget.targetName == null ? '添加可控联系人' : '验证 ${widget.targetName}'),
      content: SizedBox(
        width: 400,
        child: Form(
          key: _form,
          child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              mainAxisSize: MainAxisSize.min,
              children: [
                if (widget.targetName == null) ...[
                  Text('输入对方的连接码或 IP 地址，并使用对方的密码验证。',
                      style: TextStyle(
                          color: p.muted, fontSize: 12.5, height: 1.55)),
                  const SizedBox(height: 16),
                  TextFormField(
                    key: const ValueKey('contact-code'),
                    controller: _id,
                    style: DeskTokens.mono.copyWith(color: p.text, fontSize: 13.5),
                    decoration: const InputDecoration(
                      labelText: '对方连接码或 IP 地址',
                      prefixIcon: Icon(Icons.tag_rounded, size: 17),
                    ),
                    validator: (value) {
                      final code = contactConnectionCode(value ?? '');
                      if (code == null) return '请输入有效的连接码或 IP 地址';
                      return code == widget.localId ? '这是本机的连接码' : null;
                    },
                  ),
                ],
                const SizedBox(height: 14),
                TextFormField(
                  key: const ValueKey('contact-password'),
                  controller: _password,
                  autofocus: widget.initialId.isNotEmpty,
                  obscureText: true,
                  enableSuggestions: false,
                  autocorrect: false,
                  decoration: const InputDecoration(
                    labelText: '对方密码',
                    prefixIcon: Icon(Icons.lock_outline_rounded, size: 17),
                  ),
                  validator: (value) =>
                      value == null || value.isEmpty ? '请输入对方密码' : null,
                  onFieldSubmitted: (_) => _submit(),
                ),
                const SizedBox(height: 14),
                Container(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
                  decoration: BoxDecoration(
                    color: p.surfaceAlt,
                    borderRadius: BorderRadius.circular(10),
                    border: Border.all(color: p.border),
                  ),
                  child: Row(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Icon(Icons.info_outline_rounded,
                            size: 15, color: p.muted),
                        const SizedBox(width: 8),
                        Expanded(
                          child: Text(
                              '两台电脑连通后才会验证密码。验证成功后保存联系人，后续操作按对方的访问权限执行。',
                              style: TextStyle(
                                  color: p.muted, fontSize: 12, height: 1.55)),
                        ),
                      ]),
                ),
              ]),
        ),
      ),
      actions: [
        TextButton(
            onPressed: () => Navigator.pop(context), child: const Text('取消')),
        FilledButton(
            onPressed: _submit,
            child: Text(widget.targetName == null ? '验证并添加' : '验证并连接')),
      ],
    );
  }
}
