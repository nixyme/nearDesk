import 'dart:async';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/utils/conversation_window_registry.dart';

void main() {
  test('rapid opens share one native window and closed windows can reopen',
      () async {
    final creating = Completer<int>();
    var created = 0;
    final focused = <int>[];
    final live = <int>{};
    final registry = ConversationWindowRegistry(
        create: (_) {
          created++;
          return created == 1 ? creating.future : Future.value(8);
        },
        exists: (id) async => live.contains(id),
        focus: (id) async {
          focused.add(id);
        });
    final first = registry.open('pc9950'), second = registry.open('pc9950');
    expect(created, 1);
    live.add(7);
    creating.complete(7);
    expect(await first, 7);
    expect(await second, 7);
    expect(await registry.open('pc9950'), 7);
    expect(focused, [7]);
    expect(created, 1);
    live.clear();
    expect(await registry.open('pc9950'), 8);
    expect(created, 2);
    // A close that began for the previous window must preserve its replacement.
    registry.forget([7]);
    expect(registry.windowFor('pc9950'), 8);
    registry.forget([8]);
    expect(registry.windowFor('pc9950'), isNull);
  });
  test('a failed open does not poison future attempts or another contact',
      () async {
    var fail = true;
    final registry = ConversationWindowRegistry(
        create: (peer) async {
          if (peer == 'bad' && fail) {
            throw StateError('native window unavailable');
          }
          return peer == 'bad' ? 2 : 1;
        },
        exists: (_) async => true,
        focus: (_) async {});
    await expectLater(registry.open('bad'), throwsStateError);
    expect(await registry.open('good'), 1);
    fail = false;
    expect(await registry.open('bad'), 2);
  });
}
