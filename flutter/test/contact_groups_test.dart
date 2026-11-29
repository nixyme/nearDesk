import 'dart:async';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/models/contact_groups.dart';

void main() {
  test(
      'groups survive flat display, renaming and removal without losing contacts',
      () {
    var value = const ContactGroups()
        .rename(null, '户外')
        .assign('pc', '户外')
        .display(true);
    value = ContactGroups.decode(value.encode()).display(false);
    expect(value.group('pc'), '户外');
    value = value.rename('户外', '外场');
    expect(value.group('pc'), '外场');
    value = value.remove('外场');
    expect(value.group('pc'), '');
    expect(() => value.rename(null, ' '), throwsFormatException);
  });
  test(
      'queued edits publish only durable data and recover after a failed write',
      () async {
    String disk = '';
    bool fail = false;
    final gate = Completer<void>();
    final store = ContactGroupsStore(
        read: () async => disk,
        write: (v) async {
          await gate.future;
          if (fail) throw StateError('disk full');
          disk = v;
        });
    await store.load();
    final first = store.edit((v) => v.rename(null, 'A'));
    final second = store.edit((v) => v.assign('pc', 'A'));
    expect(store.value.names, isEmpty);
    gate.complete();
    await first;
    await second;
    expect(ContactGroups.decode(disk).group('pc'), 'A');
    fail = true;
    await expectLater(store.edit((v) => v.remove('A')), throwsStateError);
    expect(store.value.group('pc'), 'A');
    fail = false;
    await store.edit((v) => v.display(true));
    expect(store.value.grouped, isTrue);
    expect(store.error, isNull);
    store.dispose();
  });
  test('malformed storage cannot silently overwrite existing groups', () async {
    var writes = 0;
    final store = ContactGroupsStore(
        read: () async => 'broken',
        write: (_) async {
          writes++;
        });
    await store.load();
    await expectLater(store.edit((v) => v.rename(null, 'A')), throwsStateError);
    expect(writes, 0);
    store.dispose();
  });
}
