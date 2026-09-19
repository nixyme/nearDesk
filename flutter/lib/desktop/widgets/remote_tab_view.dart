import 'package:flutter/widgets.dart';
import 'package:get/get.dart';

import 'tabbar_widget.dart';

class RemoteTabView extends StatelessWidget {
  final DesktopTabController controller;

  const RemoteTabView({super.key, required this.controller});

  @override
  Widget build(BuildContext context) => Obx(() {
        final tabs = List<TabInfo>.of(controller.state.value.tabs);
        final selected = controller.state.value.selected;
        // Every requested connection must mount, even when several are opened
        // before the next frame. Keep its session until its tab is closed.
        return Stack(
          fit: StackFit.expand,
          children: [
            for (var i = 0; i < tabs.length; i++)
              Offstage(
                key: ValueKey(tabs[i].key),
                offstage: i != selected,
                child: ExcludeFocus(
                  excluding: i != selected,
                  child: TickerMode(
                    enabled: i == selected,
                    child: RepaintBoundary(child: tabs[i].page),
                  ),
                ),
              ),
          ],
        );
      });
}
