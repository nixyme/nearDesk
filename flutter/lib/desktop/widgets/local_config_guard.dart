import 'package:flutter/material.dart';
import 'package:get/get.dart';
import '../../common.dart' show buildRemoteBlock, canBeBlocked, shouldBeBlocked;

/// Restrict local access configuration without blocking the contact workspace.
class LocalConfigGuard extends StatefulWidget {
  final Widget child;
  const LocalConfigGuard({required this.child, super.key});
  @override
  State<LocalConfigGuard> createState() => _LocalConfigGuardState();
}

class _LocalConfigGuardState extends State<LocalConfigGuard>
    with WidgetsBindingObserver {
  final _blocked = false.obs;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    shouldBeBlocked(_blocked, canBeBlocked);
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      shouldBeBlocked(_blocked, canBeBlocked);
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Obx(() => _blocked.value
              ? const Padding(
                  padding: EdgeInsets.only(bottom: 12),
                  child: Text('本机当前禁止远程修改访问配置，请在这台电脑上操作。'),
                )
              : const SizedBox.shrink()),
          buildRemoteBlock(
              block: _blocked, mask: false, use: canBeBlocked, child: widget.child),
        ],
      );
}
