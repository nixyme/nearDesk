import 'package:flutter/material.dart';
import 'package:flutter_hbb/desktop/pages/conversation_page.dart';

/// The conversation window's root: a plain frame around [ConversationPage]. It owns no
/// session of its own — sends go through the shared QuickTransferManager, and the history
/// store is the single source of truth both sides write into.
class DesktopConversationScreen extends StatelessWidget {
  final Map<String, dynamic> params;

  const DesktopConversationScreen({Key? key, required this.params})
      : super(key: key);

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      backgroundColor: Theme.of(context).scaffoldBackgroundColor,
      body: ConversationPage(id: params['id'] as String? ?? ''),
    );
  }
}
