import 'package:flutter/widgets.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/desktop/widgets/remote_tab_controller.dart';
import 'package:flutter_hbb/desktop/widgets/remote_tab_view.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TabInfo tab(String id) =>
      TabInfo(key: id, label: id, page: SizedBox(key: ValueKey(id)));

  RemoteTabController controller() {
    final result = RemoteTabController();
    result.onRemoved = (_, __) {};
    addTearDown(() {
      result.clear();
      result.state.value.pageController.dispose();
      result.state.value.scrollController.dispose();
    });
    for (var i = 0; i < 8; i++) {
      result.add(tab('mini-$i'));
    }
    return result;
  }

  testWidgets('closing any background tab preserves the selected Mac mini',
      (tester) async {
    for (var closed = 0; closed < 8; closed++) {
      if (closed == 3) continue;
      final c = controller();
      c.jumpToByKey('mini-3');
      final selected = <String>[];
      c.onSelected = selected.add;
      c.remove(closed);
      await tester.pump();
      expect(c.selectedKey, 'mini-3');
      expect(selected, ['mini-3']);
      expect(c.length, 7);
    }
  });

  testWidgets('closing the active tab selects the nearest remaining session',
      (tester) async {
    final c = controller();
    c.jumpToByKey('mini-3');
    c.remove(3);
    await tester.pump();
    expect(c.selectedKey, 'mini-4');
    c.jumpToByKey('mini-7');
    c.remove(c.state.value.selected);
    await tester.pump();
    expect(c.selectedKey, 'mini-6');
  });

  testWidgets('reopening an existing peer reuses its page and activates input',
      (tester) async {
    final c = controller();
    final original = c.widget('mini-2');
    final selected = <String>[];
    c.onSelected = selected.add;
    c.add(tab('mini-2'));
    await tester.pump();
    expect(c.length, 8);
    expect(identical(c.widget('mini-2'), original), isTrue);
    expect(selected, ['mini-2']);
  });

  testWidgets('rapid switches commit only the most recent peer',
      (tester) async {
    final c = controller();
    final selected = <String>[];
    c.onSelected = selected.add;
    for (var i = 0; i < 32; i++) {
      c.jumpTo(i % c.length);
    }
    c.jumpToByKey('mini-1');
    await tester.pump();
    expect(selected, ['mini-1']);
    expect(c.selectedKey, 'mini-1');
  });

  testWidgets('closing a pending selection never activates the closed peer',
      (tester) async {
    final c = controller();
    final selected = <String>[];
    c.onSelected = selected.add;
    c.jumpToByKey('mini-4');
    c.closeBy('mini-4');
    await tester.pump();
    expect(selected, ['mini-5']);
    expect(c.widget('mini-4'), isNull);
  });

  testWidgets('clear cancels pending callbacks and later connections work',
      (tester) async {
    final c = controller();
    final selected = <String>[];
    c.onSelected = selected.add;
    c.jumpToByKey('mini-2');
    c.clear();
    await tester.pump();
    expect(selected, isEmpty);
    expect(c.selectedKey, isNull);
    c.add(tab('new-mini'));
    c.jumpToByKey('new-mini');
    await tester.pump();
    expect(selected, ['new-mini']);
  });

  testWidgets('invalid indexes leave the selected connection untouched',
      (tester) async {
    final c = controller();
    c.jumpToByKey('mini-2');
    expect(c.jumpTo(-1), isFalse);
    expect(c.jumpTo(8), isFalse);
    c.remove(-1);
    c.remove(8);
    await tester.pump();
    expect(c.selectedKey, 'mini-2');
    expect(c.length, 8);
  });

  testWidgets('32 requested desktops mount once and only the selected one ticks',
      (tester) async {
    final c = RemoteTabController();
    c.onRemoved = (_, __) {};
    final opened = <String, int>{};
    final closed = <String, int>{};
    for (var i = 0; i < 32; i++) {
      final id = 'mini-$i';
      c.add(TabInfo(
        key: id,
        label: id,
        page: _SessionPage(
          key: ValueKey(id),
          id: id,
          opened: opened,
          closed: closed,
        ),
      ));
    }
    await tester.pumpWidget(Directionality(
      textDirection: TextDirection.ltr,
      child: RemoteTabView(controller: c),
    ));
    await tester.pumpAndSettle();
    expect(opened, {for (var i = 0; i < 32; i++) 'mini-$i': 1});
    expect(closed, isEmpty);
    expect(find.text('mini-31'), findsOneWidget);
    c.jumpToByKey('mini-17');
    await tester.pumpAndSettle();
    expect(find.text('mini-17'), findsOneWidget);
    expect(find.text('mini-31'), findsNothing);
    expect(TickerMode.of(tester.element(find.text('mini-17'))), isTrue);
    expect(
        TickerMode.of(tester.element(find.text('mini-31', skipOffstage: false))),
        isFalse);
    expect(opened.values.every((count) => count == 1), isTrue);
    expect(closed, isEmpty);
    await tester.pumpWidget(const SizedBox());
    expect(closed.length, 32);
    c.clear();
    c.state.value.pageController.dispose();
    c.state.value.scrollController.dispose();
  });

  testWidgets('only the visible desktop can take focus and receive keys',
      (tester) async {
    final c = RemoteTabController();
    c.onRemoved = (_, __) {};
    final nodes = {
      for (final id in ['mini-a', 'mini-b', 'mini-c']) id: FocusNode(),
    };
    final received = <String>[];
    final opened = <String, int>{};
    final closed = <String, int>{};
    addTearDown(() {
      c.clear();
      c.state.value.pageController.dispose();
      c.state.value.scrollController.dispose();
      for (final node in nodes.values) {
        node.dispose();
      }
    });
    for (final entry in nodes.entries) {
      c.add(TabInfo(
        key: entry.key,
        label: entry.key,
        // Match the remote input scope, including its automatic focus requests.
        page: FocusScope(
          autofocus: true,
          child: Focus(
            autofocus: true,
            focusNode: entry.value,
            onKeyEvent: (_, event) {
              if (event is KeyDownEvent) received.add(entry.key);
              return KeyEventResult.handled;
            },
            child: _SessionPage(
              id: entry.key,
              opened: opened,
              closed: closed,
            ),
          ),
        ),
      ));
    }
    await tester.pumpWidget(Directionality(
      textDirection: TextDirection.ltr,
      child: FocusScope(child: RemoteTabView(controller: c)),
    ));
    await tester.pumpAndSettle();
    expect(nodes['mini-c']!.hasPrimaryFocus, isTrue);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
    expect(received, ['mini-c']);

    // A delayed background request must not steal the selected session's input.
    nodes['mini-a']!.requestFocus();
    await tester.pumpAndSettle();
    expect(nodes['mini-c']!.hasPrimaryFocus, isTrue);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyB);
    expect(received, ['mini-c', 'mini-c']);

    c.jumpToByKey('mini-b');
    await tester.pumpAndSettle();
    expect(nodes['mini-c']!.hasFocus, isFalse);
    nodes['mini-b']!.requestFocus();
    await tester.pumpAndSettle();
    nodes['mini-c']!.requestFocus();
    await tester.pumpAndSettle();
    expect(nodes['mini-b']!.hasPrimaryFocus, isTrue);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyC);
    expect(received, ['mini-c', 'mini-c', 'mini-b']);
    expect(opened, {'mini-a': 1, 'mini-b': 1, 'mini-c': 1});
    expect(closed, isEmpty);
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets(
      'same-count close/open replaces the peer and retains live sessions',
      (tester) async {
    final c = RemoteTabController();
    c.onRemoved = (_, __) {};
    final opened = <String, int>{};
    final closed = <String, int>{};
    TabInfo session(String id) => TabInfo(
          key: id,
          label: id,
          page: _SessionPage(
            key: ValueKey(id),
            id: id,
            opened: opened,
            closed: closed,
          ),
        );
    c.add(session('mini-a'));
    await tester.pumpWidget(Directionality(
      textDirection: TextDirection.ltr,
      child: RemoteTabView(controller: c),
    ));
    await tester.pumpAndSettle();
    c.add(session('mini-b'));
    await tester.pumpAndSettle();
    c.add(session('mini-c'));
    await tester.pumpAndSettle();
    expect(opened, {'mini-a': 1, 'mini-b': 1, 'mini-c': 1});
    expect(closed, isEmpty);

    c.closeBy('mini-a');
    c.add(session('mini-d'));
    await tester.pumpAndSettle();
    expect(c.length, 3);
    expect(c.selectedKey, 'mini-d');
    expect(opened['mini-d'], 1);
    expect(closed, {'mini-a': 1});
    c.jumpToByKey('mini-b');
    await tester.pumpAndSettle();
    expect(opened['mini-b'], 1);
    expect(opened['mini-c'], 1);
    expect(closed, {'mini-a': 1});
    await tester.pumpWidget(const SizedBox());
    c.clear();
    c.state.value.pageController.dispose();
    c.state.value.scrollController.dispose();
  });
}

class _SessionPage extends StatefulWidget {
  final String id;
  final Map<String, int> opened;
  final Map<String, int> closed;

  const _SessionPage({
    super.key,
    required this.id,
    required this.opened,
    required this.closed,
  });

  @override
  State<_SessionPage> createState() => _SessionPageState();
}

class _SessionPageState extends State<_SessionPage>
    with AutomaticKeepAliveClientMixin {
  @override
  bool get wantKeepAlive => true;

  @override
  void initState() {
    super.initState();
    widget.opened.update(widget.id, (value) => value + 1, ifAbsent: () => 1);
  }

  @override
  void dispose() {
    widget.closed.update(widget.id, (value) => value + 1, ifAbsent: () => 1);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    return Center(child: Text(widget.id));
  }
}
