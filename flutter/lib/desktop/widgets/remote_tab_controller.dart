import 'package:flutter/widgets.dart';

import 'tabbar_widget.dart';

/// Remote sessions keep their identity when other tabs open or close.
class RemoteTabController extends DesktopTabController {
  int _selectionRevision = 0;

  RemoteTabController() : super(tabType: DesktopTabType.remoteScreen);

  String? get selectedKey {
    final current = state.value;
    return current.selected >= 0 && current.selected < current.tabs.length
        ? current.tabs[current.selected].key
        : null;
  }

  @override
  void add(TabInfo tab) {
    final existing = state.value.tabs.indexWhere((item) => item.key == tab.key);
    if (existing >= 0) {
      // This page already exists, so there will be no initState callback.
      jumpTo(existing);
      return;
    }
    state.update((value) => value!.tabs.add(tab));
    jumpTo(length - 1, callOnSelected: false);
  }

  @override
  void remove(int index) {
    final current = state.value;
    if (index < 0 || index >= current.tabs.length) return;
    final selected = selectedKey;
    final removed = current.tabs.removeAt(index);
    current.scrollController.itemCount = current.tabs.length;
    if (current.tabs.isEmpty) {
      _selectionRevision++;
      current.selected = 0;
      state.refresh();
    } else {
      final retained = current.tabs.indexWhere((tab) => tab.key == selected);
      jumpTo(retained >= 0
          ? retained
          : (index < current.tabs.length ? index : current.tabs.length - 1));
    }
    onRemoved?.call(index, removed.key);
  }

  @override
  bool jumpTo(int index, {bool callOnSelected = true}) {
    final current = state.value;
    if (index < 0 || index >= current.tabs.length) return false;
    final key = current.tabs[index].key;
    final revision = ++_selectionRevision;
    state.update((value) => value!.selected = index);
    current.scrollController.itemCount = current.tabs.length;

    // Wait for new pages to mount, without the old fixed 100 ms delay.
    // A close or a later click invalidates this callback by identity and revision.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (revision != _selectionRevision || selectedKey != key) return;
      final selected = state.value.selected;
      if (current.scrollController.hasClients) {
        current.scrollController
            .scrollToItem(selected, center: false, animate: false);
      }
      if (callOnSelected) onSelected?.call(key);
    });
    WidgetsBinding.instance.ensureVisualUpdate();
    return true;
  }

  @override
  void clear() {
    _selectionRevision++;
    super.clear();
  }
}
