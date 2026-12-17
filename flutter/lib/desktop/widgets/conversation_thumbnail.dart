import 'dart:typed_data';
import 'package:flutter/material.dart';
import '../../models/platform_model.dart' show bind;

class ConversationThumbnail extends StatefulWidget {
  final String peer, entry;
  const ConversationThumbnail(this.peer, this.entry, {super.key});

  @override
  State<ConversationThumbnail> createState() => _ConversationThumbnailState();
}

class _ConversationThumbnailState extends State<ConversationThumbnail> {
  late final Future<Uint8List> _image = bind.mainConversationThumbnail(
      peer: widget.peer, entryId: widget.entry);

  @override
  Widget build(BuildContext context) => FutureBuilder<Uint8List>(future: _image,
      builder: (context, snapshot) {
        final bytes = snapshot.data;
        return bytes == null ? const SizedBox.shrink() : Padding(
            padding: const EdgeInsets.only(bottom: 6),
            child: Image.memory(bytes, width: 180, height: 115, fit: BoxFit.contain));
      });
}
