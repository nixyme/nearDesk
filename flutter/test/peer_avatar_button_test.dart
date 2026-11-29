import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common/widgets/peer_avatar_button.dart';
import 'package:flutter_hbb/models/peer_model.dart';

void main() {
  test('saved peers keep their name and addresses across reload and copy', () {
    final peer = Peer.fromJson({
      'id': '521851960',
      'hostname': 'DESKTOP-9950X',
      'alias': 'pc9950',
      'ip': '192.168.1.20, 2001:db8::20',
    });
    final reloaded = Peer.fromJson(peer.toJson());
    final copied = Peer.copy(reloaded);
    expect(copied.displayName, 'pc9950');
    expect(copied.id, '521851960');
    expect(copied.ipAddresses, ['192.168.1.20', '2001:db8::20']);
    expect(copied.addressLabel, 'IP: 192.168.1.20 +1');
    expect(copied.equal(peer), isTrue);
    copied.ip = '192.168.1.21';
    expect(copied.equal(peer), isFalse);
    expect(peer.toCustomJson(includingHash: false).containsKey('ip'), isFalse);
  });

  test('older records fall back to hostname and leave unknown IP honest', () {
    final peer = Peer.fromJson({'id': '123456', 'hostname': 'Field laptop'});
    expect(peer.displayName, 'Field laptop');
    expect(peer.addressLabel, 'IP: —');
    peer.hostname = '';
    expect(peer.displayName, '123456');
  });

  testWidgets(
      'one avatar click connects without selecting the surrounding card',
      (tester) async {
    var connections = 0;
    var selections = 0;
    await tester.pumpWidget(MaterialApp(
      home: Material(
        child: GestureDetector(
          onTap: () => selections++,
          onDoubleTap: () => connections++,
          child: PeerAvatarButton(
            label: 'Connect pc9950',
            onPressed: () => connections++,
            child: const SizedBox(
                width: 60, height: 60, child: Icon(Icons.computer)),
          ),
        ),
      ),
    ));
    await tester.tap(find.byIcon(Icons.computer));
    // The avatar also accepts a double click; advance its recognition timeout.
    await tester.pump(const Duration(milliseconds: 350));
    await tester.pumpAndSettle();
    expect(connections, 1);
    expect(selections, 0);
  });

  testWidgets('a double click launches only one connection', (tester) async {
    var connections = 0;
    await tester.pumpWidget(MaterialApp(
      home: Material(
        child: PeerAvatarButton(
          label: 'Connect pc9950',
          onPressed: () => connections++,
          child: const Icon(Icons.computer, size: 60),
        ),
      ),
    ));
    await tester.tap(find.byIcon(Icons.computer));
    await tester.pump(const Duration(milliseconds: 60));
    await tester.tap(find.byIcon(Icons.computer));
    await tester.pumpAndSettle();
    expect(connections, 1);
  });
}
