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

/// Keeps the copy target always accessible while staying visually whisper-quiet
/// until hovered so contact lists stay clean and calm.
class CopyableContactName extends StatefulWidget {
  final String name;
  final TextStyle? style;
  final bool subtle;
  const CopyableContactName({
    required this.name,
    this.style,
    this.subtle = true,
    super.key,
  });

  @override
  State<CopyableContactName> createState() => _CopyableContactNameState();
}

class _CopyableContactNameState extends State<CopyableContactName> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final baseColor =
        widget.style?.color ?? Theme.of(context).colorScheme.onSurface;
    final restingOpacity = widget.subtle ? 0.0 : 0.36;
    return MouseRegion(
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: Row(mainAxisSize: MainAxisSize.min, children: [
        Flexible(
          child: Tooltip(
            message: widget.name,
            child: Text(
              widget.name,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: widget.style,
            ),
          ),
        ),
        const SizedBox(width: 2),
        AnimatedOpacity(
          duration: const Duration(milliseconds: 120),
          opacity: _hovered ? 0.85 : restingOpacity,
          child: IconButton(
            tooltip: '复制名称',
            constraints: const BoxConstraints.tightFor(width: 22, height: 22),
            padding: EdgeInsets.zero,
            visualDensity: VisualDensity.compact,
            style: ButtonStyle(
              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              shape: WidgetStatePropertyAll(RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(5))),
              foregroundColor: WidgetStatePropertyAll(baseColor),
            ),
            onPressed: () => copyContactName(context, widget.name),
            icon: const Icon(Icons.content_copy_rounded, size: 12.5),
          ),
        ),
      ]),
    );
  }
}
