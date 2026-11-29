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
          ContactCredentials(_id.text.replaceAll(' ', '').trim(), _password.text));
    }
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
        scrollable: true,
        title: DeskSectionHeading(Icons.person_add_alt_1_outlined,
            widget.targetName == null ? '添加可控联系人' : '验证 ${widget.targetName}'),
        content: SizedBox(
          width: 380,
          child: Form(
            key: _form,
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              if (widget.targetName == null) ...[
                const Text('请输入对方 NearDesk 显示的连接码和密码。连接验证成功后保存为联系人。'),
                const SizedBox(height: 20),
                TextFormField(
                  key: const ValueKey('contact-code'),
                  controller: _id,
                  decoration: const InputDecoration(labelText: '对方连接码'),
                  validator: (value) {
                    final code = contactConnectionCode(value ?? '');
                    if (code == null) return '请输入有效的 NearDesk 连接码';
                    return code == widget.localId ? '这是本机的连接码' : null;
                  },
                ),
              ],
              const SizedBox(height: 16),
              TextFormField(
                key: const ValueKey('contact-password'),
                controller: _password,
                autofocus: widget.initialId.isNotEmpty,
                obscureText: true,
                enableSuggestions: false,
                autocorrect: false,
                decoration: const InputDecoration(labelText: '对方密码'),
                validator: (value) => value == null || value.isEmpty
                    ? '请输入对方密码' : null,
                onFieldSubmitted: (_) => _submit(),
              ),
              const SizedBox(height: 12),
              const Text('两台电脑连通后才会验证密码。验证成功后保存联系人，后续操作按对方的访问权限执行。',
                  style: TextStyle(fontSize: 12)),
            ]),
          ),
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context), child: const Text('取消')),
          FilledButton(onPressed: _submit,
              child: Text(widget.targetName == null ? '验证并添加' : '验证并连接')),
        ],
      );
}
