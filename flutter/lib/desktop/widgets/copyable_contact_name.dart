import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

Future<void> copyContactName(BuildContext context, String name) async {
  try {
    await Clipboard.setData(ClipboardData(text: name));
    if (context.mounted) {
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(
          const SnackBar(content: Text('已复制名称'), duration: Duration(seconds: 1)));
    }
  } catch (_) {
    if (context.mounted) {
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(
          const SnackBar(content: Text('复制失败，请重试')));
    }
  }
}

class CopyableContactName extends StatelessWidget {
  final String name;
  final TextStyle? style;
  const CopyableContactName({required this.name, this.style, super.key});

  @override
  Widget build(BuildContext context) => Row(children: [
        Flexible(child: Tooltip(message: name,
            child: Text(name, maxLines: 1, overflow: TextOverflow.ellipsis, style: style))),
        IconButton(
            tooltip: '复制名称',
            constraints: const BoxConstraints.tightFor(width: 26, height: 26),
            padding: EdgeInsets.zero,
            onPressed: () => copyContactName(context, name),
            icon: Icon(Icons.content_copy_rounded, size: 14, color: style?.color)),
      ]);
}
