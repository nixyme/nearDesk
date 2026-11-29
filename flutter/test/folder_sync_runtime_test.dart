import 'dart:convert';

import 'package:flutter_hbb/models/folder_sync_model.dart';
import 'package:flutter_hbb/models/workspace_files_runtime.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('startup waits for the native device ID before reading memberships', () async {
    var rawId = '';
    var reads = 0;
    Future<String> read() => readFolderSyncRecords(
          deviceId: () async => rawId,
          records: () async {
            reads++;
            return '[{"id":"already-native"}]';
          },
          option: (_) => throw StateError('unexpected legacy read'),
          importRecords: (_) async => fail('unexpected legacy write'),
        );
    await expectLater(read(), throwsFormatException);
    expect(reads, 0);
    rawId = '123456789';
    expect(await read(), '[{"id":"already-native"}]');
    expect(reads, 1);
  });

  test('first boot imports legacy settings with the raw ID and adopts the winning native record', () async {
    for (final id in ['123456789', 'workstation-7']) {
      var stored = '';
      final legacy = jsonEncode([{
        'id': 'same-folder', 'local_root': '/work', 'peer': 'laptop-5',
        'remote_root': '/laptop/work',
      }]);
      final actual = await readFolderSyncRecords(
        deviceId: () async => id,
        records: () async => stored,
        option: (key) => key == legacyFolderSyncOption ? legacy : '',
        importRecords: (value) async {
          final proposal = (jsonDecode(value) as List).single;
          expect(proposal['owner'], id);
          expect(proposal['participants'][0]['peer'], id);
          expect(proposal['participants'][1]['peer'], 'laptop-5');
          stored = '[{"id":"received-concurrently"}]';
        },
      );
      expect(actual, stored);
    }
  });

  test('failed or unconfirmed native migration remains retryable', () async {
    final legacy = jsonEncode([{
      'id': 'folder', 'local_root': '/a', 'peer': 'peer', 'remote_root': '/b',
    }]);
    for (final rejected in [true, false]) {
      await expectLater(readFolderSyncRecords(
        deviceId: () async => '123456',
        records: () async => '',
        option: (key) => key == legacyFolderSyncOption ? legacy : '',
        importRecords: (_) async {
          if (rejected) throw StateError('not writable');
        },
      ), throwsStateError);
    }
  });
}
