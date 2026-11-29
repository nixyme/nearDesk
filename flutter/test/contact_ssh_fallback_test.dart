import 'package:flutter_hbb/models/contact_ssh_fallback.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  final timeout = {
    'type': 'error',
    'title': 'Connection Error',
    'text': 'Connection timed out'
  };
  test('one pre-login transport failure opens at most one fallback', () {
    final route = ContactSshFallback();
    expect(route.take(timeout), isTrue);
    expect(route.take(timeout), isFalse);
    route.finish();
    expect(route.cancelled, isTrue);
  });
  test('authentication, host key and permission failures never switch routes',
      () {
    for (final event in [
      {
        'type': 're-input-password',
        'title': 'Password',
        'text': 'Wrong password'
      },
      {
        'type': 'error',
        'title': 'Connection Error',
        'text': 'host key mismatch'
      },
      {
        'type': 'error',
        'title': 'Connection Error',
        'text': 'permission denied'
      },
      {'type': 'wait-remote-accept-nook', 'title': '', 'text': ''},
    ]) {
      final route = ContactSshFallback();
      expect(route.take(event), isFalse);
      expect(route.take(timeout), isFalse);
    }
    expect((ContactSshFallback()..finish()).take(timeout), isFalse);
  });
}
