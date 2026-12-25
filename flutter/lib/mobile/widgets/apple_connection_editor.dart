import 'package:flutter/material.dart';

import '../../common.dart';
import '../../common/widgets/apple_connections.dart';
import '../../desktop/pages/contact_pair_dialog.dart' show ContactCredentials;
import '../../models/peer_tab_model.dart';
import '../../models/platform_model.dart';

Future<void> showMobileConnectionEditor(BuildContext context, String id) async {
  final page = Scaffold.maybeOf(context)?.context ?? context;
  final localId = await bind.mainGetMyId();
  await appleConnections.refresh(localId);
  if (!page.mounted) return;
  final entry = await showDialog<ContactCredentials>(
    context: page,
    builder: (_) => AppleConnections(
      localId: localId,
      initialId: id,
      allowPrompt: true,
      onSaved: (savedId) {
        if (!page.mounted) return;
        final model = gFFI.peerTabModel;
        final recent = PeerTabIndex.recent.index;
        if (model.isVisibleEnabled[recent] && model.currentTab != recent) {
          model.setCurrentTabCachedPeers([]);
          model.setCurrentTab(recent);
        }
        ScaffoldMessenger.of(page).showSnackBar(SnackBar(
          content: Text(model.isVisibleEnabled[recent]
              ? '已保存到「${model.tabTooltip(recent)}」'
              : '连接已保存，当前已隐藏「${model.tabTooltip(recent)}」'),
          action: SnackBarAction(
            label: '编辑',
            onPressed: () {
              if (page.mounted) showMobileConnectionEditor(page, savedId);
            },
          ),
        ));
      },
    ),
  );
  if (!page.mounted || entry == null || entry.id == localId) return;
  connect(page, entry.id,
      password: entry.password.isEmpty ? null : entry.password);
}
