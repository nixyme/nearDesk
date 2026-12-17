import 'package:flutter/material.dart';
import 'package:flutter/gestures.dart';
import 'package:url_launcher/url_launcher.dart';

/// Formats only local text spans. Links retain their visible destination and images,
/// HTML and unsupported syntax remain selectable text.
class ConversationMarkdown extends StatefulWidget {
  final String text;
  final TextStyle style;
  const ConversationMarkdown(this.text, {required this.style, super.key});

  @override
  State<ConversationMarkdown> createState() => _ConversationMarkdownState();
}

class _ConversationMarkdownState extends State<ConversationMarkdown> {
  static final _inline = RegExp(
      r'\x60{3}[^\n\x60]*\n([\s\S]*?)\x60{3}|\x60([^\x60\n]+)\x60|\*\*([^*\n]+)\*\*|\*([^*\n]+)\*|\[([^\[\]\n]{1,256})\]\((https?://[^\s()]{1,2048})\)');
  static final _bullet = RegExp(r'^(?:-|\*) ', multiLine: true);
  final _links = <TapGestureRecognizer>[];
  late List<InlineSpan> _spans = _parse();

  @override
  void didUpdateWidget(covariant ConversationMarkdown oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.text != widget.text) {
      _release();
      _spans = _parse();
    }
  }

  @override
  void dispose() { _release(); super.dispose(); }

  void _release() {
    for (final link in _links) { link.dispose(); }
    _links.clear();
  }

  Future<void> _open(Uri uri) async {
    final open = await showDialog<bool>(context: context, builder: (dialog) =>
      AlertDialog(title: const Text('在浏览器打开链接？'), content: SelectableText(uri.toString()),
        actions: [TextButton(onPressed: () => Navigator.pop(dialog, false), child: const Text('取消')),
          FilledButton(onPressed: () => Navigator.pop(dialog, true), child: const Text('打开'))]));
    if (open == true && mounted) {
      try { if (await launchUrl(uri, mode: LaunchMode.externalApplication)) return; }
      catch (_) {}
      if (mounted) ScaffoldMessenger.maybeOf(context)?.showSnackBar(const SnackBar(content: Text('无法打开此链接')));
    }
  }

  List<InlineSpan> _parse() {
    final content = widget.text;
    final spans = <InlineSpan>[];
    void literal(String part) => spans.add(TextSpan(text: part.replaceAll(_bullet, '• ')));
    var start = 0;
    for (final match in _inline.allMatches(content)) {
      if (match.start > start) literal(content.substring(start, match.start));
      if (match[1] != null || match[2] != null) {
        spans.add(TextSpan(text: match[1] ?? match[2], style: const TextStyle(fontFamily: 'monospace')));
      } else if (match[3] != null) {
        spans.add(TextSpan(text: match[3], style: const TextStyle(fontWeight: FontWeight.bold)));
      } else if (match[4] != null) {
        spans.add(TextSpan(text: match[4], style: const TextStyle(fontStyle: FontStyle.italic)));
      } else {
        final uri = Uri.tryParse(match[6]!);
        if (uri != null && uri.host.isNotEmpty && uri.userInfo.isEmpty &&
            (match.start == 0 || content[match.start - 1] != '!')) {
          final link = TapGestureRecognizer()..onTap = () => _open(uri);
          _links.add(link);
          spans.add(TextSpan(text: '${match[5]} (${match[6]})', recognizer: link,
              style: const TextStyle(decoration: TextDecoration.underline)));
        } else {
          spans.add(TextSpan(text: match[0]));
        }
      }
      start = match.end;
    }
    if (start < content.length) literal(content.substring(start));
    return spans;
  }

  @override
  Widget build(BuildContext context) => SelectableText.rich(TextSpan(style: widget.style, children: _spans));
}
